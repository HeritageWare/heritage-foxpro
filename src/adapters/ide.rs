//! Project workspace and loopback transport for the desktop shell.

use std::cell::RefCell;
use std::error::Error;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use heritage_foxpro::{dbf, forms, prg, project};
use tiny_http::{Header, Method, Request, Response, Server};

mod designer;

use super::{dbf_output, form_output, form_web};
use crate::application::{
    build_plan::{self, BuildIssue, MemberState},
    completion,
    designer::Designer,
    forms::{self as form_app, FormSource},
    paths::{
        MAX_DBF_BYTES, has_extension, project_relative, read_input, resolve, scoped_path, sidecar,
    },
    program::{self, MAX_PRG_BYTES},
    projects,
    query::{self, QuerySource},
    source_editor::{SourceEditor, decode_source},
};

const MAX_PROJECT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PROJECTS: usize = 512;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

pub struct Args {
    root: Option<PathBuf>,
    open: Option<PathBuf>,
    port: u16,
}

impl Args {
    pub fn parse(options: &[OsString]) -> Option<Self> {
        let (pairs, remainder) = options.as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        let mut root = None;
        let mut open = None;
        let mut port = None;
        for [option, value] in pairs {
            match option.to_str()? {
                "--root" if root.is_none() => root = Some(PathBuf::from(value)),
                "--open" if open.is_none() => open = Some(PathBuf::from(value)),
                "--port" if port.is_none() => port = Some(value.to_str()?.parse().ok()?),
                _ => return None,
            }
        }
        if open.is_some() && root.is_none() {
            return None;
        }
        Some(Self {
            root,
            open,
            port: port.unwrap_or(0),
        })
    }
}

pub fn serve(args: Args, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, args.port);
    let mut workspace = Workspace::open(args)?;
    let server = Server::http(address).map_err(io::Error::other)?;
    let authority = server
        .server_addr()
        .to_ip()
        .ok_or("missing local address")?
        .to_string();
    let origin = format!("http://{authority}");
    writeln!(output, "{origin}/")?;
    output.flush()?;
    for mut request in server.incoming_requests() {
        let response = if header(&request, "Host") != Some(&authority) {
            Reply::error(403, "Expected the local workspace host.")
        } else {
            workspace.route(&mut request, &origin)
        };
        let _ = request.respond(response.into_http());
    }
    Ok(())
}

struct Workspace {
    root: PathBuf,
    creation_enabled: bool,
    projects: Vec<PathBuf>,
    selected: Option<usize>,
    loaded: Option<(usize, LoadedProject)>,
    session: Option<FormSession>,
    designer: Option<Designer>,
    next_designer: u64,
    class_designer: Option<Designer>,
    designer_path: Option<PathBuf>,
    designer_dir: Option<PathBuf>,
    debugger: Option<designer::DebugSession>,
    next_debugger: u64,
    source_editor: Option<SourceEditor>,
    next_source_editor: u64,
    command: prg::CommandSession,
    command_count: usize,
}

struct LoadedProject {
    directory: PathBuf,
    members: Vec<Member>,
}

struct Member {
    entry: project::Entry,
    file: Option<PathBuf>,
}

impl Workspace {
    fn open(args: Args) -> Result<Self, Box<dyn Error>> {
        let browse = args.root.is_some();
        let root = args
            .root
            .map_or_else(std::env::current_dir, Ok)?
            .canonicalize()?;
        if !root.is_dir() {
            return Err("expected a project folder".into());
        }
        let open = args
            .open
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    root.join(path)
                }
            })
            .map(|path| scoped_path(&path, Some(&root)))
            .transpose()?;
        if open
            .as_ref()
            .is_some_and(|path| !path.is_file() || !has_extension(path, "pjx"))
        {
            return Err("expected a .pjx project file".into());
        }
        let mut projects = if browse { discover(&root)? } else { Vec::new() };
        if let Some(path) = &open
            && !projects.contains(path)
        {
            projects.push(path.clone());
        }
        projects.sort();
        let selected = open
            .and_then(|path| projects.iter().position(|item| *item == path))
            .or_else(|| (projects.len() == 1).then_some(0));
        Ok(Self {
            root,
            creation_enabled: browse,
            projects,
            selected,
            loaded: None,
            session: None,
            designer: None,
            next_designer: 0,
            class_designer: None,
            designer_path: None,
            designer_dir: None,
            debugger: None,
            next_debugger: 0,
            source_editor: None,
            next_source_editor: 0,
            command: prg::CommandSession::default(),
            command_count: 0,
        })
    }

    fn route(&mut self, request: &mut Request, origin: &str) -> Reply {
        let (route, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
        let result = match (request.method(), route) {
            (&Method::Get, "/") => {
                return Reply::new("text/html", include_str!("../../ui/web/ide.html"));
            }
            (&Method::Get, "/theme-init.js") => {
                return Reply::new(
                    "text/javascript",
                    include_str!("../../ui/web/theme-init.js"),
                );
            }
            (&Method::Get, "/designer.js") => {
                return Reply::new("text/javascript", include_str!("../../ui/web/designer.js"));
            }
            (&Method::Get, "/workspace-windows.js") => {
                return Reply::new(
                    "text/javascript",
                    include_str!("../../ui/web/workspace-windows.js"),
                );
            }
            (&Method::Get, "/menus.js") => {
                return Reply::new("text/javascript", include_str!("../../ui/web/menus.js"));
            }
            (&Method::Get, "/menu-catalog.json") => {
                return Reply::new(
                    "application/json",
                    include_str!("../../ui/web/menu-catalog.json"),
                );
            }
            (&Method::Get, "/vfp-members.json") => {
                return Reply::new(
                    "application/json",
                    include_str!("../../coverage/vfp-members.json"),
                );
            }
            (&Method::Get, "/code-editor.js") => {
                return Reply::new(
                    "text/javascript",
                    include_str!("../../ui/web/code-editor.js"),
                );
            }
            (&Method::Get, "/coverage.js") => {
                return Reply::new("text/javascript", include_str!("../../ui/web/coverage.js"));
            }
            (&Method::Get, "/vfp-help.json") => {
                return Reply::new(
                    "application/json",
                    include_str!("../../coverage/vfp-help.json"),
                );
            }
            (&Method::Get, "/implementation-coverage.json") => {
                return Reply::new(
                    "application/json",
                    include_str!("../../coverage/implementation.json"),
                );
            }
            (&Method::Get, "/vfp-errors.json") => {
                return Reply::new("application/json", describe_error_catalog());
            }
            (&Method::Get, "/coverage-cases.json") => {
                return Reply::new(
                    "application/json",
                    include_str!("../../coverage/cases.json"),
                );
            }
            (&Method::Get, "/icons.svg") => {
                return Reply::new("image/svg+xml", include_str!("../../ui/web/icons.svg"));
            }
            (&Method::Get, "/ide.css") => {
                return Reply::new("text/css", include_str!("../../ui/web/ide.css"));
            }
            (&Method::Get, "/ide.js") => {
                return Reply::new("text/javascript", include_str!("../../ui/web/ide.js"));
            }
            (&Method::Get, "/api/projects") => {
                return Reply::new("application/json", self.catalog());
            }
            (&Method::Get, "/api/browse") => {
                let Some((target, start)) = query.rsplit_once("&start=") else {
                    return Reply::error(400, "Missing Browse page.");
                };
                let Ok(start) = start.parse::<usize>() else {
                    return Reply::error(400, "Invalid Browse selection.");
                };
                if let Some(alias) = target.strip_prefix("alias=") {
                    let alias = percent_decode(alias);
                    if alias.is_empty() {
                        return Reply::error(400, "Invalid Browse alias.");
                    }
                    self.browse_alias(&alias, start)
                } else if let Some((project, Some(asset))) = request_ids(target, true) {
                    self.browse(project, asset, start)
                } else {
                    return Reply::error(400, "Invalid Browse selection.");
                }
            }
            (&Method::Post, "/api/browse/edit") => match action_body(request, origin, 16384) {
                Ok(body) => self.browse_edit(&body),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/browse/append") => match action_body(request, origin, 512) {
                Ok(body) => self.browse_append(&body),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/browse/toggle-delete") => {
                match action_body(request, origin, 512) {
                    Ok(body) => self.browse_toggle_delete(&body),
                    Err(reply) => return reply,
                }
            }
            (&Method::Get, "/api/project" | "/api/asset" | "/preview") => {
                let Some(ids) = request_ids(query, route != "/api/project") else {
                    return Reply::error(400, "Invalid project or member ID.");
                };
                self.inspect_asset(route, ids)
            }
            (&Method::Get, "/api/project/build-plan") => {
                let Some((id, None)) = request_ids(query, false) else {
                    return Reply::error(400, "Invalid project ID.");
                };
                self.describe_build_plan(id)
            }
            (&Method::Get, "/api/data-session") => return self.data_session_reply(),
            (&Method::Post, "/api/data-session/action") => match action_body(request, origin, 4096)
            {
                Ok(body) => self.data_session_action(&body),
                Err(reply) => return reply,
            },
            (&Method::Get, "/api/source/work-areas") => {
                return Reply::new("application/json", self.work_areas_json());
            }
            (&Method::Post, "/api/source/open") => match run_ids(request, origin) {
                Ok((project, asset)) => self.open_source(project, asset),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/source/save") => {
                match action_body(request, origin, 4 * MAX_PRG_BYTES + 32) {
                    Ok(body) => self.save_source(&body),
                    Err(reply) => return reply,
                }
            }
            (&Method::Post, "/api/designer/open") => match run_ids(request, origin) {
                Ok((project, asset)) => self.open_designer(project, asset),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/designer/save") => match action_body(request, origin, 65536) {
                Ok(body) => self.save_designer(&body),
                Err(reply) => return reply,
            },
            (
                &Method::Post,
                "/api/designer/control/add"
                | "/api/designer/control/delete"
                | "/api/designer/tab-order"
                | "/api/designer/data-environment/add"
                | "/api/designer/data-environment/remove",
            ) => {
                let route = route.to_owned();
                match action_body(request, origin, 4096) {
                    Ok(body) => self.edit_designer_layout(&route, &body),
                    Err(reply) => return reply,
                }
            }
            (&Method::Post, "/api/designer/method/open" | "/api/designer/method/save") => {
                let save = route.ends_with("/save");
                match action_body(request, origin, if save { 1024 * 1024 + 256 } else { 256 }) {
                    Ok(body) => self.designer_method(&body, save),
                    Err(reply) => return reply,
                }
            }
            (
                &Method::Post,
                route @ ("/api/table-designer/open"
                | "/api/table-designer/save"
                | "/api/menu-designer/open"
                | "/api/menu-designer/save"
                | "/api/class-designer/open"
                | "/api/class-designer/method/open"
                | "/api/class-designer/method/save"
                | "/api/debugger/start"
                | "/api/debugger/step"
                | "/api/report/preview"
                | "/api/query-designer/open"
                | "/api/query-designer/save"
                | "/api/report-designer/open"
                | "/api/report-designer/save"
                | "/api/code-references/search"
                | "/api/class-browser/inspect"),
            ) => {
                let route = route.to_owned();
                let limit = match route.as_str() {
                    "/api/class-designer/method/save" => 1024 * 1024,
                    "/api/table-designer/save"
                    | "/api/menu-designer/save"
                    | "/api/query-designer/save"
                    | "/api/report-designer/save" => 512 * 1024,
                    _ => 4096,
                };
                match action_body(request, origin, limit) {
                    Ok(body) => self.designer_action(&route, &body),
                    Err(reply) => return reply,
                }
            }
            (&Method::Get, "/api/run/status") => {
                let body = self.session.as_ref().map_or_else(
                    || r#"{"kind":"idle"}"#.to_owned(),
                    |session| {
                        session
                            .update
                            .lock()
                            .unwrap()
                            .clone()
                            .unwrap_or_else(|| r#"{"kind":"active"}"#.to_owned())
                    },
                );
                return Reply::new("application/json", body);
            }
            (&Method::Post, "/api/run/clear-events") => match action_body(request, origin, 1) {
                Ok(body) if body == "1" => {
                    if let Some(session) = &self.session
                        && session.waiting.load(Ordering::Acquire)
                    {
                        session.clear.store(true, Ordering::Release);
                    }
                    return Reply::new("application/json", "{}");
                }
                Ok(_) => return Reply::error(400, "Invalid clear events action."),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/form/close") => match action_body(request, origin, 1) {
                Ok(body) if body == "1" => {
                    self.session = None;
                    return Reply::new("application/json", "{}");
                }
                Ok(_) => return Reply::error(400, "Invalid form close action."),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/command") => match action_body(request, origin, 4096) {
                Ok(source) => self.command(&source),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/project/run") => match action_body(request, origin, 24) {
                Ok(body) => match body.parse() {
                    Ok(id) => self.run_main(id),
                    Err(_) => return Reply::error(400, "Invalid project ID."),
                },
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/project/create") => match action_body(request, origin, 256) {
                Ok(name) => self.create_project(&name),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/project/new-file") => match action_body(request, origin, 2048) {
                Ok(body) => self.new_project_file(&body),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/project/edit") => match action_body(request, origin, 2048) {
                Ok(body) => self.edit_project(&body),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/run") => match run_ids(request, origin) {
                Ok((project, asset)) => self.run_member(project, asset),
                Err(reply) => return reply,
            },
            _ => return Reply::error(404, "Unknown workspace route."),
        };
        result.unwrap_or_else(|error| Reply::error(422, error.to_string()))
    }

    fn data_session_reply(&self) -> Reply {
        let data_session = self.command.data_session();
        let snapshot = data_session.snapshot();
        let database = data_session
            .active_database()
            .and_then(|path| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .map_or_else(String::new, |name| {
                format!(r#","database":{}"#, json(&name))
            });
        let selected = snapshot
            .selected
            .as_deref()
            .map_or_else(|| "null".to_owned(), json);
        let mut out = format!(
            r#"{{"deleted":{}{database},"selected":{selected},"areas":["#,
            snapshot.deleted
        );
        for (index, area) in snapshot.areas.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            write!(
                out,
                r#"{{"area":{},"alias":{},"path":{},"recno":{},"reccount":{},"bof":{},"eof":{},"deleted":{},"fields":{}}}"#,
                area.area, json(&area.alias), json(area.path.as_deref().unwrap_or_default()),
                area.recno, area.reccount, area.bof, area.eof, area.deleted, area.fields,
            ).expect("String writes cannot fail");
        }
        out.push_str("]}");
        Reply::new("application/json", out)
    }

    fn data_session_action(&self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let data = self.command.data_session();
        let (action, argument) = body
            .split_once('\n')
            .ok_or("Expected a data session action and argument.")?;
        if argument.is_empty() || argument.contains(['\r', '\n']) {
            return Err("Invalid data session action argument.".into());
        }
        match (action, argument) {
            ("select", alias) => data.select(alias)?,
            ("close", alias) => data.close(alias)?,
            ("deleted", "on") => data.set_deleted(true),
            ("deleted", "off") => data.set_deleted(false),
            ("open", relative) if has_extension(Path::new(relative), "dbf") => {
                let path = resolve(&self.root, &self.root, relative)
                    .ok_or("Expected a .dbf file within the workspace.")?;
                let rel = path.strip_prefix(&self.root)?.to_string_lossy();
                let _ = data.ensure_writable_alias(&path, &rel)?;
            }
            _ => return Err("Invalid data session action.".into()),
        }
        Ok(self.data_session_reply())
    }

    fn work_areas_json(&self) -> String {
        let mut areas = self.command.open_work_areas();
        areas.sort_by_key(|area| area.number);
        let mut out = String::from("[");
        for (index, area) in areas.into_iter().enumerate() {
            let (number, selected) = (area.number, area.selected);
            if index != 0 {
                out.push(',');
            }
            write!(
                out,
                r#"{{"area":{number},"selected":{selected},"alias":{},"fields":["#,
                json(&area.alias)
            )
            .expect("String writes cannot fail");
            for (index, field) in area.table.fields.iter().enumerate() {
                if index != 0 {
                    out.push(',');
                }
                write!(
                    out,
                    r#"{{"name":{},"kind":{},"width":{},"decimals":{}}}"#,
                    json(&field.name),
                    json(&char::from(field.kind).to_string()),
                    field.width,
                    field.decimals
                )
                .expect("String writes cannot fail");
            }
            out.push_str("]}");
        }
        out.push(']');
        out
    }

    fn open_source(&mut self, project: usize, asset: usize) -> Result<Reply, Box<dyn Error>> {
        self.load(project)?;
        let loaded = &self.loaded.as_ref().ok_or("No project open.")?.1;
        let member = loaded.member(asset)?;
        if member.view() != "source" {
            return Err("Select a source file to edit.".into());
        }
        self.next_source_editor = self
            .next_source_editor
            .checked_add(1)
            .ok_or("Editor ID limit reached.")?;
        let path = member.path(&self.root)?;
        let editor = SourceEditor::open(path.clone(), self.next_source_editor)?;
        let files = if has_extension(&path, "txt") {
            Vec::new()
        } else {
            let members: Vec<_> = loaded
                .members
                .iter()
                .filter_map(|member| member.file.as_deref())
                .collect();
            completion::index(&self.root, &members)
        };
        let body = format!(
            r#"{{"id":"{}","text":{},"workAreas":{},"objects":{}}}"#,
            editor.id,
            json(&editor.text()?),
            self.work_areas_json(),
            describe_completion(&self.root, &loaded.directory, &path, &files),
        );
        self.source_editor = Some(editor);
        Ok(Reply::new("application/json", body))
    }

    fn save_source(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let (id, draft) = body.split_once('\n').ok_or("Invalid source save action.")?;
        let editor = self
            .source_editor
            .as_mut()
            .filter(|editor| id.parse() == Ok(editor.id))
            .ok_or("The source editor has expired. Reopen the file.")?;
        editor.save(&self.root, draft)?;
        Ok(Reply::new("application/json", "{}"))
    }

    fn open_designer(&mut self, project: usize, asset: usize) -> Result<Reply, Box<dyn Error>> {
        self.load(project)?;
        let loaded = &self.loaded.as_ref().ok_or("No project open.")?.1;
        let member = loaded.member(asset)?;
        if member.view() != "form" {
            return Err("Select a form to modify.".into());
        }
        self.next_designer = self
            .next_designer
            .checked_add(1)
            .ok_or("Designer ID limit reached.")?;
        let path = member.path(&self.root)?;
        let designer = Designer::open(&self.root, path.clone(), self.next_designer)?;
        let mut body = describe_designer(&designer)?;
        let cursors = designer::describe_cursors(&self.root, &loaded.directory, &path)?;
        body.pop();
        write!(body, r#","cursors":{cursors}}}"#)?;
        self.designer_dir = Some(loaded.directory.clone());
        self.designer_path = Some(path);
        self.designer = Some(designer);
        Ok(Reply::new("application/json", body))
    }

    fn save_designer(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let designer = self
            .designer
            .as_mut()
            .ok_or("No form is open in the designer.")?;
        let (id, lines) = body
            .split_once('\n')
            .ok_or("Expected designer ID and property changes.")?;
        if id.parse::<u64>().ok() != Some(designer.id()) {
            return Err("The designer is out of date. Reopen the form.".into());
        }
        let mut changes = heritage_foxpro::forms::PropertyEdits::new();
        for (index, line) in lines.split('\n').enumerate() {
            if index == 256 {
                return Err("Too many property changes in one save.".into());
            }
            let mut fields = line.splitn(3, '\t');
            let [Some(row), Some(key), Some(value)] = [fields.next(), fields.next(), fields.next()]
            else {
                return Err("Expected an object, property, and value.".into());
            };
            let row = row.parse()?;
            if !designer.contains_row(row) {
                return Err("The object is outside the editable form layout.".into());
            }
            if changes
                .entry(row)
                .or_default()
                .insert(key.to_owned(), value.to_owned())
                .is_some()
            {
                return Err("Duplicate property change.".into());
            }
        }
        designer.save(&self.root, &changes)?;
        Ok(Reply::new("application/json", describe_designer(designer)?))
    }

    fn edit_designer_layout(&mut self, route: &str, body: &str) -> Result<Reply, Box<dyn Error>> {
        let designer = self
            .designer
            .as_mut()
            .ok_or("No form is open in the designer.")?;
        let mut lines = body.lines();
        if lines.next().and_then(|value| value.parse::<u64>().ok()) != Some(designer.id()) {
            return Err("The designer is out of date. Reopen the form.".into());
        }
        let args = lines.collect::<Vec<_>>();
        let selected = match (route, args.as_slice()) {
            ("/api/designer/control/add", [class, left, top]) => {
                Some(designer.add_control(&self.root, class, left.parse()?, top.parse()?)?)
            }
            ("/api/designer/control/delete", [row]) => {
                designer.delete_control(&self.root, row.parse()?)?;
                None
            }
            ("/api/designer/tab-order", [rows]) => {
                let rows = rows
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<Vec<_>, _>>()?;
                designer.set_tab_order(&self.root, &rows)?;
                None
            }
            ("/api/designer/data-environment/add", [table_path, alias]) => {
                designer.add_cursor(&self.root, table_path, alias)?;
                None
            }
            ("/api/designer/data-environment/remove", [alias]) => {
                designer.remove_cursor(&self.root, alias)?;
                None
            }
            _ => return Err("Invalid designer layout request.".into()),
        };
        let mut snapshot = describe_designer(designer)?;
        if let (Some(dir), Some(path)) = (&self.designer_dir, &self.designer_path) {
            let cursors = designer::describe_cursors(&self.root, dir, path)?;
            snapshot.pop();
            write!(snapshot, r#","cursors":{cursors}}}"#)?;
        }
        if let Some(row) = selected {
            snapshot.pop();
            write!(snapshot, r#","selectedRow":{row}}}"#)?;
        }
        Ok(Reply::new("application/json", snapshot))
    }

    fn designer_method(&mut self, body: &str, save: bool) -> Result<Reply, Box<dyn Error>> {
        let designer = self
            .designer
            .as_mut()
            .ok_or("No form is open in the designer.")?;
        let mut fields = body.splitn(4, '\n');
        let (Some(id), Some(row), Some(method)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err("Expected a designer ID, object row, and method name.".into());
        };
        if id.parse::<u64>().ok() != Some(designer.id()) {
            return Err("The designer is out of date. Reopen the form.".into());
        }
        if !forms::method_identifier(method) {
            return Err("Invalid method name.".into());
        }
        let row = row.parse()?;
        let body = match (save, fields.next()) {
            (true, Some(body)) => {
                designer.save_method(&self.root, row, method, body)?;
                String::new()
            }
            (false, None) => format!(r#","body":{}"#, json(&designer.method_body(row, method)?)),
            _ => return Err("Invalid method action body.".into()),
        };
        let object = designer.object(row)?;
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"designer":"{}","row":{row},"object":{},"method":{},"methods":{}{body}}}"#,
                designer.id(),
                json(&object.name),
                json(method),
                describe_methods(&object)?,
            ),
        ))
    }

    fn command(&mut self, source: &str) -> Result<Reply, Box<dyn Error>> {
        if self.command_count >= 512 {
            return Err("Command Window session limit reached. Reopen the workspace to start a new session.".into());
        }
        self.command_count += 1;
        let mut output = BoundedOutput::default();
        let directory = self
            .loaded
            .as_ref()
            .map_or(self.root.as_path(), |(_, project)| &project.directory);
        let mut tables = program::CommandTables::new(&self.root, directory);
        let diagnostic = self
            .command
            .execute_with_host(source, &mut tables, &mut output)
            .err();
        let text = json(&output.string()?);
        let body = if let Some(error) = diagnostic {
            format!(
                r#"{{"output":{text},"error":{},"diagnostic":{}}}"#,
                json(&error.to_string()),
                describe_diagnostic(&error)
            )
        } else {
            format!(r#"{{"output":{text},"error":null}}"#)
        };
        Ok(Reply::new("application/json", body))
    }

    fn catalog(&self) -> String {
        let mut response = String::from("{\"projects\":[");
        for (id, path) in self.projects.iter().enumerate() {
            if id > 0 {
                response.push(',');
            }
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            let path = path
                .strip_prefix(&self.root)
                .unwrap_or(path)
                .to_string_lossy();
            write!(
                response,
                r#"{{"id":{id},"name":{},"path":{}}}"#,
                json(&name),
                json(&path)
            )
            .unwrap();
        }
        let selected = self
            .selected
            .map_or_else(|| "null".into(), |id| id.to_string());
        write!(
            response,
            r#"],"selected":{selected},"canCreate":{}}}"#,
            self.creation_enabled
        )
        .unwrap();
        response
    }

    fn create_project(&mut self, name: &str) -> Result<Reply, Box<dyn Error>> {
        if !self.creation_enabled {
            return Err("Open a project directory before creating a project.".into());
        }
        if self.projects.len() >= MAX_PROJECTS {
            return Err("The workspace project limit has been reached.".into());
        }
        let root = scoped_path(&self.root, Some(&self.root))?;
        let path = projects::create(&root, name)?;
        self.selected = Some(self.projects.len());
        self.projects.push(path);
        Ok(Reply::new("application/json", self.catalog()))
    }

    fn read_project(&self, id: usize) -> Result<project::Project, Box<dyn Error>> {
        let path = self.projects.get(id).ok_or("Unknown project ID.")?;
        let memo = sidecar(&self.root, path, "pjt").ok_or("Missing project memo file (.pjt).")?;
        let table = read_input(&scoped_path(path, Some(&self.root))?, MAX_PROJECT_BYTES)?;
        let memo = read_input(&memo, MAX_PROJECT_BYTES)?;
        Ok(project::parse(&table, &memo)?)
    }

    fn new_project_file(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let lines = body.lines().collect::<Vec<_>>();
        let [id, kind, name] = lines.as_slice() else {
            return Err("Expected a project ID, starter type, and relative path.".into());
        };
        let [kind] = kind.as_bytes() else {
            return Err("Expected a single project member type.".into());
        };
        let id = id.parse::<usize>()?;
        let project = self.projects.get(id).ok_or("Unknown project ID.")?;
        projects::new_file(&self.root, project, *kind, name)?;
        self.loaded = None;
        self.inspect_asset("/api/project", (id, None))
    }

    fn edit_project(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let mut parts = body.splitn(4, '\n');
        let id = parts
            .next()
            .ok_or("Missing project ID.")?
            .parse::<usize>()?;
        let action = parts.next().ok_or("Missing project action.")?;
        let argument = parts.next().ok_or("Missing project member.")?;
        let path = self.projects.get(id).ok_or("Unknown project ID.")?;
        let (edit, expected) = if action == "add" {
            if parts.next().is_some() {
                return Err("Expected a single relative file path.".into());
            }
            let kind = match Path::new(argument)
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("prg") => b'P',
                Some("scx") => b'K',
                Some("qpr") => b'Q',
                Some("vcx") => b'V',
                Some("dbf") => b'D',
                Some("dbc") => b'd',
                Some("mnx") => b'M',
                Some("frx") => b'R',
                Some("lbx") => b'B',
                Some("fll") => b'L',
                Some("app" | "exe") => b'Z',
                Some("txt") => b'T',
                _ => return Err("Unsupported project member type.".into()),
            };
            (
                project::Edit::Add {
                    name: argument,
                    kind,
                },
                None,
            )
        } else {
            let index = argument.parse::<usize>()?;
            let expected_name = parts.next().ok_or("Missing project member name.")?;
            let snapshot = self.read_project(id)?;
            let expected = snapshot
                .entries
                .into_iter()
                .nth(index)
                .ok_or("Project member changed. Reopen the project.")?;
            if expected.name != expected_name {
                return Err("Project member changed. Reopen the project.".into());
            }
            let edit = match action {
                "remove" => project::Edit::Remove(index),
                "main" => project::Edit::SetMain(index),
                "exclude" | "include" => project::Edit::SetExcluded {
                    index,
                    excluded: action == "exclude",
                },
                _ => return Err("Unknown project action.".into()),
            };
            (edit, Some(expected))
        };
        projects::edit(&self.root, path, edit, expected.as_ref())?;
        self.loaded = None;
        self.inspect_asset("/api/project", (id, None))
    }

    fn describe_build_plan(&self, id: usize) -> Result<Reply, Box<dyn Error>> {
        let project = self.read_project(id)?;
        let path = self
            .projects
            .get(id)
            .and_then(|path| path.parent())
            .ok_or("Missing project folder.")?;
        let plan = build_plan::plan(&project, &self.root, path);
        let mut response = String::from(r#"{"members":["#);
        for member in plan.members {
            if member.index > 0 {
                response.push(',');
            }
            let state = match member.state {
                MemberState::Included => "Included",
                MemberState::Excluded => "Excluded",
                MemberState::Missing => "Missing",
            };
            write!(
                response,
                r#"{{"name":{},"state":{},"main":{}}}"#,
                json(&member.entry.name),
                json(state),
                plan.main == Some(member.index)
            )
            .unwrap();
        }
        response.push_str(r#"],"issues":["#);
        for (index, issue) in plan.issues.iter().enumerate() {
            if index > 0 {
                response.push(',');
            }
            let diagnostic = match issue {
                BuildIssue::MissingMember(id) => {
                    format!("Missing member: {}", project.entries[*id].name)
                }
                BuildIssue::NoMain => "No Main program or form is set.".to_owned(),
                BuildIssue::MultipleMain => "More than one member is marked Main.".to_owned(),
                BuildIssue::InvalidMain(id) => {
                    format!("Invalid Main: {}", project.entries[*id].name)
                }
            };
            response.push_str(&json(&diagnostic));
        }
        response.push_str("]}");
        Ok(Reply::new("application/json", response))
    }

    fn load(&mut self, id: usize) -> Result<(), Box<dyn Error>> {
        if self
            .loaded
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            return Ok(());
        }
        let project = self.read_project(id)?;
        let path = self.projects.get(id).ok_or("Unknown project ID.")?;
        let directory = path.parent().ok_or("Missing project folder.")?.to_owned();
        let members = project
            .entries
            .into_iter()
            .map(|entry| {
                let relative = project_relative(&entry.name, &project.home_dir);
                let file = relative
                    .and_then(|relative| resolve(&self.root, &directory, &relative))
                    .filter(|path| path.is_file());
                Member { entry, file }
            })
            .collect();
        self.loaded = Some((id, LoadedProject { directory, members }));
        Ok(())
    }

    fn inspect_asset(
        &mut self,
        route: &str,
        (id, asset): (usize, Option<usize>),
    ) -> Result<Reply, Box<dyn Error>> {
        self.load(id)?;
        let loaded = &self.loaded.as_ref().unwrap().1;
        let Some(asset) = asset else {
            let path = &self.projects[id];
            return Ok(Reply::new(
                "application/json",
                loaded.describe(path, &self.root),
            ));
        };
        let member = loaded.member(asset)?;
        let path = member.path(&self.root)?;
        if route == "/preview" {
            let args = loaded.form_source(&self.root, &path, false)?;
            let mut output = BoundedOutput::default();
            form_output::preview(args, &mut output)?;
            return Ok(Reply::new("text/html", output.string()?));
        }
        let text = match member.view() {
            "source" => decode_source(&read_input(&path, MAX_PRG_BYTES)?)?,
            "table" => {
                let input = read_input(&path, MAX_DBF_BYTES)?;
                let mut output = BoundedOutput::default();
                dbf_output::inspect(&dbf::Table::parse(&input)?, &mut output)?;
                output.string()?
            }
            _ => format!(
                "File: {}\nBytes: {}\n",
                member.entry.name,
                path.metadata()?.len()
            ),
        };
        Ok(Reply::new(
            "application/json",
            format!(r#"{{"text":{}}}"#, json(&text)),
        ))
    }

    fn browse(
        &mut self,
        project: usize,
        asset: usize,
        start: usize,
    ) -> Result<Reply, Box<dyn Error>> {
        const PAGE_SIZE: usize = 50;
        self.load(project)?;
        let member = self
            .loaded
            .as_ref()
            .ok_or("No open project.")?
            .1
            .member(asset)?;
        if member.view() != "table" {
            return Err("Select a DBF table to browse.".into());
        }
        let path = member.path(&self.root)?;
        let rel = path
            .strip_prefix(&self.root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let data = self.command.data_session();
        if let Ok(alias) = data.ensure_writable_alias(&path, &rel) {
            return self.browse_alias(&alias, start);
        }
        let input = read_input(&path, MAX_DBF_BYTES)?;
        let table = dbf::Table::parse(&input)?;
        let total = table.record_count;
        if start > 0 && (start >= total || !start.is_multiple_of(PAGE_SIZE)) {
            return Err("The requested Browse page is outside the table.".into());
        }
        let mut output = BoundedOutput::default();
        dbf_output::rows_page(&table, false, start, PAGE_SIZE, &mut output)?;
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"start":{start},"total":{total},"pageSize":{PAGE_SIZE},"writable":false,"text":{}}}"#,
                json(&output.string()?)
            ),
        ))
    }

    fn browse_alias(&self, alias: &str, start: usize) -> Result<Reply, Box<dyn Error>> {
        const PAGE_SIZE: usize = 50;
        let data = self.command.data_session();
        let page = data.browse_page(alias, start, PAGE_SIZE)?;
        Ok(Reply::new("application/json", describe_browse_page(&page)))
    }

    fn browse_edit(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let mut parts = body.splitn(4, '\n');
        let [Some(alias), Some(recno), Some(field), Some(value)] =
            [parts.next(), parts.next(), parts.next(), parts.next()]
        else {
            return Err("Expected alias, record number, field name, and value.".into());
        };
        let recno: usize = recno.parse()?;
        let mut data = self.command.data_session();
        data.edit_cell(alias, recno, field, value)?;
        Ok(Reply::new("application/json", r#"{"ok":true}"#))
    }

    fn browse_append(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let alias = body.trim();
        if alias.is_empty() {
            return Err("Expected a table alias.".into());
        }
        let mut data = self.command.data_session();
        let recno = data.append_blank_in(alias)?;
        Ok(Reply::new(
            "application/json",
            format!(r#"{{"recno":{recno}}}"#),
        ))
    }

    fn browse_toggle_delete(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let (alias, recno) = body
            .split_once('\n')
            .ok_or("Expected alias and record number.")?;
        let recno: usize = recno.parse()?;
        let mut data = self.command.data_session();
        let deleted = data.toggle_delete_in(alias, recno)?;
        Ok(Reply::new(
            "application/json",
            format!(r#"{{"deleted":{deleted}}}"#),
        ))
    }

    fn run_main(&mut self, id: usize) -> Result<Reply, Box<dyn Error>> {
        self.load(id)?;
        let project = &self.loaded.as_ref().ok_or("No open project.")?.1;
        let mut mains = project
            .members
            .iter()
            .enumerate()
            .filter(|(_, member)| member.entry.main);
        let (asset, _) = mains.next().ok_or("The project has no Main member.")?;
        if mains.next().is_some() {
            return Err("The project has multiple Main members.".into());
        }
        self.run_member(id, asset)
    }

    fn run_member(&mut self, id: usize, asset: usize) -> Result<Reply, Box<dyn Error>> {
        self.load(id)?;
        let loaded = &self.loaded.as_ref().ok_or("No open project.")?.1;
        let path = loaded.member(asset)?.path(&self.root)?;
        let target = if has_extension(&path, "scx") {
            FormRun::Direct(loaded.form_source(&self.root, &path, true)?)
        } else if has_extension(&path, "prg") {
            FormRun::Project {
                root: self.root.clone(),
                directory: loaded.directory.clone(),
                members: loaded
                    .members
                    .iter()
                    .filter_map(|member| member.file.clone())
                    .collect(),
                path,
            }
        } else if has_extension(&path, "qpr") {
            let mut output = BoundedOutput::default();
            let result = query::execute(
                loaded.query_source(path),
                Some(&self.root),
                &self.command.data_session(),
            )?;
            super::sql_output::tsv(&result, &mut output)?;
            return Ok(Reply::new(
                "application/json",
                finished_run(&output.string()?, None),
            ));
        } else {
            return Err("No runtime entry point for this member type.".into());
        };
        let (session, report) = FormSession::start(target, self.command.data_session())?;
        if report.keep_session {
            self.session = Some(session);
        }
        if report.failed_to_start {
            return Ok(Reply::error(422, report.body));
        }
        Ok(Reply::new("application/json", report.body))
    }
}

fn describe_diagnostic(error: &prg::Error) -> String {
    let reference = error.code().and_then(prg::error_reference);
    let kind = match error.kind() {
        prg::ErrorKind::VisualFoxPro(_) => "vfp",
        prg::ErrorKind::Host => "host",
        _ => "heritage",
    };
    format!(
        r#"{{"line":{},"message":{},"program":{},"code":{},"reference":{},"kind":"{kind}"}}"#,
        error.line(),
        json(error.message()),
        error.program().map_or_else(|| "null".into(), json),
        error
            .code()
            .map_or_else(|| "null".into(), |code| code.to_string()),
        reference.map_or_else(
            || "null".into(),
            |entry| format!(
                r#"{{"title":{},"url":{}}}"#,
                json(entry.title),
                json(&entry.url())
            )
        )
    )
}

fn describe_error_catalog() -> String {
    let mut out = format!(r#"{{"source":{},"errors":["#, json(prg::ERROR_INDEX_URL));
    for (index, entry) in prg::error_catalog().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write!(
            out,
            r#"{{"code":{},"title":{},"url":{},"condition":{}}}"#,
            entry.code,
            json(entry.title),
            json(&entry.url()),
            entry
                .runtime_condition()
                .map_or_else(|| "null".into(), json),
        )
        .expect("writing to String");
    }
    out.push_str("]}");
    out
}

fn describe_methods(object: &forms::Object) -> Result<String, String> {
    let names = forms::stored_methods(&object.methods)?
        .iter()
        .map(|method| json(method.name))
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!("[{names}]"))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn describe_browse_page(page: &heritage_foxpro::data_session::BrowsePage) -> String {
    let mut tsv = String::from("recno\tdeleted");
    for field in &page.fields {
        tsv.push('\t');
        tsv.push_str(&field.name);
    }
    tsv.push('\n');
    for row in &page.rows {
        let _ = write!(tsv, "{}\t{}", row.recno, row.deleted);
        for val in &row.values {
            tsv.push('\t');
            match val {
                None => tsv.push('N'),
                Some(text) => {
                    tsv.push('V');
                    for ch in text.chars() {
                        tsv.push(if matches!(ch, '\t' | '\r' | '\n') {
                            ' '
                        } else {
                            ch
                        });
                    }
                }
            }
        }
        tsv.push('\n');
    }
    let mut out = format!(
        r#"{{"alias":{},"writable":{},"start":{},"total":{},"pageSize":{},"fields":["#,
        json(&page.alias),
        page.writable,
        page.start,
        page.total,
        page.page_size,
    );
    for (i, field) in page.fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            r#"{{"name":{},"kind":{},"width":{},"decimals":{}}}"#,
            json(&field.name),
            json(&field.kind.to_string()),
            field.width,
            field.decimals
        );
    }
    out.push_str(r#"],"rows":["#);
    for (i, row) in page.rows.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            r#"{{"recno":{},"deleted":{},"values":["#,
            row.recno, row.deleted
        );
        for (j, value) in row.values.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            match value {
                None => out.push_str("null"),
                Some(text) => out.push_str(&json(text)),
            }
        }
        out.push_str("]}");
    }
    let _ = write!(out, r#"],"text":{}}}"#, json(&tsv));
    out
}

fn describe_designer(designer: &Designer) -> Result<String, Box<dyn Error>> {
    let objects = designer.objects()?;
    let mut out = format!(
        r#"{{"id":"{}","name":{},"objects":["#,
        designer.id(),
        json(&objects[0].1.name)
    );
    for (index, (row, object)) in objects.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let tab_index = object
            .properties
            .get("tabindex")
            .and_then(|value| value.parse::<i32>().ok())
            .map_or_else(|| "null".into(), |value| value.to_string());
        write!(
            out,
            r#"{{"row":{row},"name":{},"class":{},"methods":{},"tabIndex":{tab_index},"properties":{{"#,
            json(&object.name),
            json(&object.base_class),
            describe_methods(object)?
        )?;
        let mut emitted = std::collections::BTreeSet::new();
        let mut first = true;
        for key in ["left", "top", "width", "height", "caption"] {
            if !first {
                out.push(',');
            }
            first = false;
            emitted.insert(key.to_owned());
            let value = object.properties.get(key).map_or("", String::as_str);
            write!(out, r#""{key}":{}"#, json(value))?;
        }
        for (key, value) in &object.properties {
            let lower = key.to_ascii_lowercase();
            if emitted.insert(lower.clone()) {
                out.push(',');
                write!(out, r#"{}:{}"#, json(&lower), json(value))?;
            }
        }
        out.push_str("}}");
    }
    out.push_str("]}");
    Ok(out)
}

impl LoadedProject {
    fn member(&self, id: usize) -> Result<&Member, Box<dyn Error>> {
        self.members
            .get(id)
            .ok_or_else(|| "Unknown project member ID.".into())
    }

    fn describe(&self, path: &Path, root: &Path) -> String {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let path = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
        let mut response = format!(
            r#"{{"name":{},"path":{},"entries":["#,
            json(&name),
            json(&path)
        );
        for (id, member) in self.members.iter().enumerate() {
            if id > 0 {
                response.push(',');
            }
            let entry = &member.entry;
            write!(
                response,
                r#"{{"id":{id},"name":{},"kind":{},"main":{},"excluded":{},"available":{},"view":"{}","category":"{}"}}"#,
                json(&entry.name), json(&member.kind()), entry.main, entry.excluded, member.file.is_some(), member.view(), member.category()
            ).unwrap();
        }
        response.push_str("]}");
        response
    }

    fn query_source(&self, source: PathBuf) -> QuerySource {
        let parent = source.parent().unwrap_or(&self.directory);
        let mut databases: Vec<_> = self
            .members
            .iter()
            .filter_map(|member| member.file.as_deref())
            .filter(|path| has_extension(path, "dbc"))
            .collect();
        databases.sort_unstable();
        databases.dedup();
        let database_path = match databases.as_slice() {
            [path] => Some(*path),
            paths => {
                let mut nearby = paths
                    .iter()
                    .copied()
                    .filter(|path| path.parent() == Some(parent));
                nearby.next().filter(|_| nearby.next().is_none())
            }
        };
        QuerySource {
            directory: database_path
                .and_then(Path::parent)
                .unwrap_or(parent)
                .to_owned(),
            database: database_path
                .and_then(Path::file_stem)
                .and_then(|name| name.to_str())
                .map(str::to_owned),
            path: source,
        }
    }

    fn form_source(
        &self,
        root: &Path,
        path: &Path,
        live: bool,
    ) -> Result<FormSource, Box<dyn Error>> {
        let members: Vec<_> = self
            .members
            .iter()
            .filter_map(|member| member.file.as_deref())
            .collect();
        form_app::project_source(root, path, live, &members)
    }
}

impl Member {
    fn path(&self, root: &Path) -> Result<PathBuf, Box<dyn Error>> {
        let file = self
            .file
            .as_ref()
            .ok_or("Project member is unavailable inside the selected folder.")?;
        Ok(scoped_path(file, Some(root))?)
    }

    fn view(&self) -> &'static str {
        let name = self.entry.name.rsplit(['\\', '/']).next().unwrap_or("");
        let path = Path::new(name);
        if has_extension(path, "scx") {
            "form"
        } else if ["prg", "qpr", "h", "mpr", "txt"]
            .iter()
            .any(|ext| has_extension(path, ext))
        {
            "source"
        } else if has_extension(path, "dbf") {
            "table"
        } else {
            "metadata"
        }
    }

    fn category(&self) -> &'static str {
        match self.entry.kind {
            b'd' | b'D' | b'Q' => "Data",
            b'K' | b'R' | b'B' => "Documents",
            b'V' => "Classes",
            b'P' | b'L' | b'Z' => "Code",
            _ => "Other",
        }
    }

    fn kind(&self) -> String {
        match self.entry.kind {
            b'K' => "Forms",
            b'P' => "Programs",
            b'L' => "API Libraries",
            b'Z' => "Applications",
            b'Q' => "Queries",
            b'V' => "Class Libraries",
            b'd' => "Databases",
            b'D' => "Free Tables",
            b'R' => "Reports",
            b'B' => "Labels",
            b'M' => "Menus",
            b'T' => "Text Files",
            _ => "Other Files",
        }
        .into()
    }
}

fn discover(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut pending = vec![(root.to_owned(), 0)];
    let mut scanned = 0;
    while let Some((folder, depth)) = pending.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            scanned += 1;
            if scanned > 50_000 || paths.len() >= MAX_PROJECTS {
                return Err(io::Error::other(
                    "Project discovery limit exceeded. Choose a smaller folder.",
                ));
            }
            let kind = entry.file_type()?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_dir() && depth < 24 {
                pending.push((entry.path(), depth + 1));
            } else if kind.is_file() && has_extension(&entry.path(), "pjx") {
                paths.push(entry.path());
            }
        }
    }
    Ok(paths)
}

enum FormRun {
    Direct(FormSource),
    Project {
        root: PathBuf,
        directory: PathBuf,
        members: Vec<PathBuf>,
        path: PathBuf,
    },
}

struct RunReport {
    keep_session: bool,
    failed_to_start: bool,
    body: String,
}

struct FormSession {
    stop: Arc<AtomicBool>,
    clear: Arc<AtomicBool>,
    waiting: Arc<AtomicBool>,
    update: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Clone, Default)]
struct RunOutput(Arc<Mutex<BoundedOutput>>);

impl RunOutput {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap().0).into_owned()
    }
}

impl Write for RunOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type RunSender = Arc<Mutex<Option<mpsc::SyncSender<RunReport>>>>;

#[derive(Clone)]
struct RunPublisher {
    sender: RunSender,
    waiting: Arc<AtomicBool>,
    update: Arc<Mutex<Option<String>>>,
    revision: Rc<std::cell::Cell<u64>>,
    output: RunOutput,
}

impl RunPublisher {
    fn forms_ready(&self, urls: Vec<String>, waiting: bool) -> io::Result<()> {
        let revision = self.revision.get() + 1;
        self.revision.set(revision);
        self.waiting.store(waiting, Ordering::Release);
        let first = urls.first().map_or("", String::as_str);
        let forms = urls
            .iter()
            .map(|url| json(url))
            .collect::<Vec<_>>()
            .join(",");
        let body = format!(
            r#"{{"kind":"url","output":{},"programOutput":{},"forms":[{forms}],"waiting":{waiting},"revision":{revision}}}"#,
            json(first),
            json(&self.output.text()),
        );
        let mut sender = self.sender.lock().unwrap();
        if urls.is_empty() && !waiting && sender.is_some() {
            return Ok(());
        }
        if let Some(sender) = sender.take() {
            sender
                .send(RunReport {
                    keep_session: true,
                    failed_to_start: false,
                    body: body.clone(),
                })
                .map_err(io::Error::other)?;
        }
        *self.update.lock().unwrap() = Some(body);
        Ok(())
    }
}

fn finished_run(output: &str, error: Option<&(dyn Error + 'static)>) -> String {
    match error {
        Some(error) => {
            if let Some(diagnostic) = error.downcast_ref::<prg::Error>() {
                format!(
                    r#"{{"kind":"error","output":{},"diagnostic":{}}}"#,
                    json(output),
                    describe_diagnostic(diagnostic)
                )
            } else {
                format!(
                    r#"{{"kind":"failure","output":{},"message":{}}}"#,
                    json(output),
                    json(&error.to_string())
                )
            }
        }
        None => format!(
            r#"{{"kind":"text","output":{},"programOutput":""}}"#,
            json(output)
        ),
    }
}

fn run_forms(
    target: FormRun,
    data: heritage_foxpro::data_session::DataSession,
    output: &mut RunOutput,
    publisher: &RunPublisher,
    stop: Arc<AtomicBool>,
    clear: Arc<AtomicBool>,
) -> Result<(), Box<dyn Error>> {
    let control = form_web::LoopControl {
        stop: Some(&stop),
        clear: None,
        modal: false,
    };
    match target {
        FormRun::Direct(source) => {
            let execution = match source.project_root.as_deref() {
                Some(root) => {
                    let directory = source.path.parent().unwrap_or(root);
                    program::FormExecution::with_workspace(data, root, directory)
                }
                None => program::FormExecution::with_data_session(data),
            };
            form_web::FormGroup::new(0)?
                .pump(
                    vec![source],
                    execution,
                    control,
                    &mut |_| Err("This form has no project loader.".into()),
                    &mut |urls| publisher.forms_ready(urls, false),
                )
                .map(drop)
        }
        FormRun::Project {
            root,
            directory,
            members,
            path,
        } => {
            let group = Rc::new(RefCell::new(None));
            let pump_group: Rc<RefCell<Option<form_web::FormGroup>>> = Rc::clone(&group);
            let pump_root = root.clone();
            let pump_members = members.clone();
            let pump_publisher = publisher.clone();
            let pump_stop = Arc::clone(&stop);
            let pump_clear = Arc::clone(&clear);
            let modal_root = root.clone();
            let modal_members = members.clone();
            let is_modal = Box::new(move |path: &Path| {
                let members: Vec<_> = modal_members.iter().map(PathBuf::as_path).collect();
                let form = form_app::project_source(&modal_root, path, false, &members)
                    .and_then(|source| form_app::load(source, false))
                    .map_err(|error| error.to_string())?;
                Ok(form_app::window_type(&form.form) == 1)
            });
            let pump: program::PumpForms = Box::new(move |paths, execution, modal| {
                let mut group = pump_group.borrow_mut();
                let result = (|| {
                    if group.is_none() {
                        *group = Some(form_web::FormGroup::new(0)?);
                    }
                    let forms = group.as_mut().expect("initialized form group");
                    let sources = project_form_sources(&pump_root, &pump_members, paths)?;
                    let control = form_web::LoopControl {
                        stop: Some(&pump_stop),
                        clear: (!modal).then_some(&*pump_clear),
                        modal,
                    };
                    let state = forms.pump(
                        sources,
                        execution,
                        control,
                        &mut |path| project_form_source(&pump_root, &pump_members, &path),
                        &mut |urls| pump_publisher.forms_ready(urls, true),
                    )?;
                    if modal {
                        pump_clear.store(false, Ordering::Release);
                    }
                    pump_publisher.forms_ready(forms.urls(), false)?;
                    Ok(state)
                })();
                result.map_err(|error: Box<dyn Error>| error.to_string())
            });
            let Some(forms) = program::run_with_events(
                &root,
                &directory,
                path,
                output,
                Some(program::ProjectEvents {
                    pump,
                    clear,
                    is_modal,
                }),
                data,
            )?
            else {
                return Ok(());
            };
            let sources = project_form_sources(&root, &members, forms.paths)?;
            let mut group = match group.borrow_mut().take() {
                Some(group) => group,
                None => form_web::FormGroup::new(0)?,
            };
            group
                .pump(
                    sources,
                    forms.execution,
                    control,
                    &mut |path| project_form_source(&root, &members, &path),
                    &mut |urls| publisher.forms_ready(urls, false),
                )
                .map(drop)
        }
    }
}

fn project_form_source(
    root: &Path,
    members: &[PathBuf],
    path: &Path,
) -> Result<FormSource, Box<dyn Error>> {
    let members: Vec<_> = members.iter().map(PathBuf::as_path).collect();
    form_app::project_source(root, path, true, &members)
}

fn project_form_sources(
    root: &Path,
    members: &[PathBuf],
    paths: Vec<PathBuf>,
) -> Result<Vec<FormSource>, Box<dyn Error>> {
    let members: Vec<_> = members.iter().map(PathBuf::as_path).collect();
    paths
        .into_iter()
        .map(|path| form_app::project_source(root, &path, true, &members))
        .collect()
}

impl FormSession {
    fn start(
        target: FormRun,
        data: heritage_foxpro::data_session::DataSession,
    ) -> Result<(Self, RunReport), Box<dyn Error>> {
        let stop = Arc::new(AtomicBool::new(false));
        let clear = Arc::new(AtomicBool::new(false));
        let update = Arc::new(Mutex::new(None));
        let waiting = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_clear = Arc::clone(&clear);
        let thread_waiting = Arc::clone(&waiting);
        let thread_update = Arc::clone(&update);
        let (sender, receiver) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("foxpro-project".into())
            .spawn(move || {
                let sender = Arc::new(Mutex::new(Some(sender)));
                let mut output = RunOutput::default();
                let publisher = RunPublisher {
                    sender: Arc::clone(&sender),
                    update: Arc::clone(&thread_update),
                    waiting: Arc::clone(&thread_waiting),
                    revision: Rc::default(),
                    output: output.clone(),
                };
                let result = run_forms(
                    target,
                    data,
                    &mut output,
                    &publisher,
                    thread_stop,
                    thread_clear,
                );
                thread_waiting.store(false, Ordering::Release);
                let startup = sender.lock().unwrap().take();
                let body = finished_run(
                    &output.text(),
                    result.as_ref().err().map(|error| error.as_ref()),
                );
                if let Some(sender) = startup {
                    let failure = result
                        .as_ref()
                        .err()
                        .filter(|error| !error.is::<prg::Error>());
                    let _ = sender.send(RunReport {
                        keep_session: false,
                        failed_to_start: failure.is_some(),
                        body: failure.map_or(body, |error| error.to_string()),
                    });
                } else {
                    *thread_update.lock().unwrap() = Some(body);
                }
            })?;
        let session = Self {
            stop,
            clear,
            waiting,
            update,
            thread: Some(thread),
        };
        let report = receiver.recv_timeout(Duration::from_secs(10))?;
        Ok((session, report))
    }
}

impl Drop for FormSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take().filter(|thread| thread.is_finished()) {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
struct BoundedOutput(Vec<u8>);

impl BoundedOutput {
    fn string(self) -> Result<String, Box<dyn Error>> {
        Ok(String::from_utf8(self.0)?)
    }
}

impl Write for BoundedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_OUTPUT_BYTES - self.0.len() {
            return Err(io::Error::other(
                "Output exceeds the workspace display limit.",
            ));
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn request_ids(query: &str, needs_asset: bool) -> Option<(usize, Option<usize>)> {
    let (project, asset) = if needs_asset {
        let (project, asset) = query.split_once('&')?;
        (project, Some(asset.strip_prefix("asset=")?.parse().ok()?))
    } else {
        (query, None)
    };
    Some((project.strip_prefix("project=")?.parse().ok()?, asset))
}

fn run_ids(request: &mut Request, origin: &str) -> Result<(usize, usize), Reply> {
    let body = action_body(request, origin, 48)?;
    let ids = || {
        let (project, asset) = body.split_once(':')?;
        Some((project.parse().ok()?, asset.parse().ok()?))
    };
    ids().ok_or_else(|| Reply::error(400, "Invalid project or member ID."))
}

fn action_body(request: &mut Request, origin: &str, limit: usize) -> Result<String, Reply> {
    if header(request, "Origin") != Some(origin)
        || header(request, "X-HeritageWare-Event") != Some("1")
    {
        return Err(Reply::error(403, "Expected a same-origin action."));
    }
    if !header(request, "Content-Type")
        .is_some_and(|kind| kind.split(';').next() == Some("text/plain"))
        || request.headers().iter().any(|header| {
            ["Expect", "Upgrade", "Transfer-Encoding"]
                .iter()
                .any(|name| header.field.equiv(name))
        })
    {
        return Err(Reply::error(400, "Expected a plain-text action."));
    }
    let length = request
        .body_length()
        .filter(|length| (1..=limit).contains(length))
        .ok_or_else(|| Reply::error(400, "Invalid action length."))?;
    let mut bytes = vec![0; length];
    request
        .as_reader()
        .read_exact(&mut bytes)
        .map_err(|_| Reply::error(400, "Could not read the action."))?;
    String::from_utf8(bytes).map_err(|_| Reply::error(400, "Expected UTF-8 action text."))
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    let mut values = request
        .headers()
        .iter()
        .filter(|header| header.field.equiv(name));
    let first = values.next()?;
    values.next().is_none().then(|| first.value.as_str())
}

fn describe_completion(
    root: &Path,
    directory: &Path,
    source: &Path,
    files: &[completion::File],
) -> String {
    let mut output = format!(
        r#"{{"directory":{},"source":{},"files":["#,
        json(&completion::relative(root, directory).unwrap_or_default()),
        json(&completion::relative(root, source).unwrap_or_default()),
    );
    for (index, file) in files.iter().enumerate() {
        if index != 0 {
            output.push(',');
        }
        write!(output, r#"{{"path":{},"records":["#, json(&file.path)).unwrap();
        for (index, object) in file.objects.iter().enumerate() {
            if index != 0 {
                output.push(',');
            }
            write!(
                output,
                r#"{{"name":{},"parent":{},"base":{},"class":{},"library":{},"properties":[{}],"methods":[{}]}}"#,
                json(&object.name),
                json(&object.parent),
                json(&object.base),
                json(&object.class),
                object.library.as_deref().map_or_else(|| "null".into(), json),
                object.properties.iter().map(|name| json(name)).collect::<Vec<_>>().join(","),
                object.methods.iter().map(|name| json(name)).collect::<Vec<_>>().join(","),
            ).unwrap();
        }
        output.push_str("]}");
    }
    output.push_str("]}");
    output
}

pub(crate) fn json(value: &str) -> String {
    let mut escaped = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            ch if ch <= '\u{001f}' => write!(escaped, "\\u{:04x}", u32::from(ch)).unwrap(),
            ch => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

struct Reply {
    status: u16,
    kind: &'static str,
    body: String,
}

impl Reply {
    fn new(kind: &'static str, body: impl Into<String>) -> Self {
        Self {
            status: 200,
            kind,
            body: body.into(),
        }
    }

    fn error(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            kind: "text/plain",
            body: body.into(),
        }
    }

    fn into_http(self) -> Response<io::Cursor<Vec<u8>>> {
        let mut response = Response::from_string(self.body).with_status_code(self.status);
        let mime = format!("{}; charset=utf-8", self.kind);
        for (name, value) in [
            ("Content-Type", mime.as_str()),
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
            ("X-Frame-Options", "SAMEORIGIN"),
            ("Referrer-Policy", "no-referrer"),
            (
                "Content-Security-Policy",
                "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self'; frame-src 'self' http://127.0.0.1:*; frame-ancestors 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'",
            ),
        ] {
            response
                .add_header(Header::from_bytes(name, value).expect("valid fixed response header"));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpStream;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("heritage-foxpro-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn project_program_runs_mpr_and_qpr_inside_workspace() {
        let temp = TempDir::new("menu-and-query-programs");
        let root = temp.0.canonicalize().unwrap().join("workspace");
        let directory = root.join("project");
        fs::create_dir_all(&directory).unwrap();
        fs::create_dir(root.join("Menus")).unwrap();
        fs::write(
            root.join("Menus/Menu.MPR"),
            b"LPARAMETERS caption\n? caption\nDO Listed.qpr",
        )
        .unwrap();
        fs::write(
            root.join("Menus/Listed.QPR"),
            b"SELECT id FROM items INTO CURSOR listed",
        )
        .unwrap();
        let main = directory.join("main.prg");
        fs::write(
            &main,
            br#"CREATE CURSOR items (id I)
APPEND BLANK
REPLACE id WITH 42
DO menus\menu.mpr WITH 'Menu started'
? ALIAS(), id"#,
        )
        .unwrap();
        let mut output = Vec::new();
        program::run(&root, &directory, main.clone(), &mut output).unwrap();
        assert_eq!(output, b"\r\nMenu started\r\nLISTED 42");

        fs::write(temp.0.join("outside.mpr"), b"? 'Outside'").unwrap();
        fs::write(&main, br"DO ..\..\outside.mpr").unwrap();
        output.clear();
        let error = program::run(&root, &directory, main, &mut output).unwrap_err();
        assert!(
            error.to_string().contains("was not found inside"),
            "{error}"
        );
        assert!(output.is_empty());
    }

    #[test]
    fn project_program_loads_relative_and_root_libraries() {
        let temp = TempDir::new("program-libraries");
        let root = temp.0.canonicalize().unwrap();
        let directory = root.join("Project");
        fs::create_dir(&directory).unwrap();
        fs::create_dir(root.join("Shared")).unwrap();
        fs::write(
            root.join("Shared/Menu.MPR"),
            b"PROCEDURE MenuProcedure\n? 'Menu procedure'\nENDPROC\nDEFINE CLASS MenuClass AS Custom\nCaption = 'Menu class'\nENDDEFINE",
        )
        .unwrap();
        fs::write(
            directory.join("Local.PRG"),
            b"PROCEDURE LocalProcedure\n? 'Local procedure'\nENDPROC",
        )
        .unwrap();
        let (table, memo) = forms::starter_class().unwrap();
        fs::write(root.join("Controls.VCX"), table).unwrap();
        fs::write(root.join("Controls.VCT"), memo).unwrap();
        let main = directory.join("main.prg");
        fs::write(
            &main,
            br#"SET PROCEDURE TO '..\shared\menu.MpR'
DO MenuProcedure
SET PROCEDURE TO '..\shared\menu'
DO MenuProcedure
SET PROCEDURE TO local
DO LocalProcedure
SET CLASSLIB TO controls
visual = CREATEOBJECT('Class1')
? visual.Caption
SET CLASSLIB TO '..\shared\menu'
menu = CREATEOBJECT('MenuClass')
? menu.Caption"#,
        )
        .unwrap();
        let mut output = Vec::new();
        program::run(&root, &directory, main, &mut output).unwrap();
        assert_eq!(
            output,
            b"\r\nMenu procedure\r\nMenu procedure\r\nLocal procedure\r\nClass1\r\nMenu class"
        );
    }

    #[test]
    fn project_read_events_publishes_zero_forms_and_resumes_on_clear() {
        let temp = TempDir::new("read-events-zero-forms");
        let (scx, sct) = forms::starter().unwrap();
        let row = forms::indexed_objects(&scx, &sct, false)
            .unwrap()
            .into_iter()
            .find(|(_, object)| object.base_class.eq_ignore_ascii_case("form"))
            .unwrap()
            .0;
        let (scx, sct) = forms::update_methods(&scx, &sct, row, "Init", "RETURN .F.").unwrap();
        fs::write(temp.0.join("cancelled.scx"), scx).unwrap();
        fs::write(temp.0.join("cancelled.sct"), sct).unwrap();
        let (pjx, pjt) = project::empty_project("demo.pjx", "").unwrap();
        let (pjx, pjt) = project::edit(
            &pjx,
            &pjt,
            project::Edit::Add {
                name: "main.prg",
                kind: b'P',
            },
        )
        .unwrap();
        let (pjx, pjt) = project::edit(&pjx, &pjt, project::Edit::SetMain(0)).unwrap();
        fs::write(temp.0.join("demo.pjx"), pjx).unwrap();
        fs::write(temp.0.join("demo.pjt"), pjt).unwrap();
        let main = temp.0.join("main.prg");
        fs::write(&main, []).unwrap();
        let mut workspace = Workspace::open(Args {
            root: Some(temp.0.clone()),
            open: None,
            port: 0,
        })
        .unwrap();
        let server = Server::http((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = server.server_addr().to_ip().unwrap();
        let origin = format!("http://{address}");
        let timeout = Duration::from_secs(3);
        let mut request = |method: &str, path: &str, body: &str| {
            let mut stream = TcpStream::connect_timeout(&address, timeout).unwrap();
            stream.set_read_timeout(Some(timeout)).unwrap();
            write!(
                stream,
                "{method} {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nContent-Type: text/plain\r\nX-HeritageWare-Event: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            )
            .unwrap();
            let mut request = server.recv_timeout(timeout).unwrap().unwrap();
            let reply = workspace.route(&mut request, &origin);
            request.respond(reply.into_http()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            response
        };

        for open_form in ["DO FORM cancelled.scx\n", ""] {
            fs::write(
                &main,
                format!("? 'Before events'\n{open_form}READ EVENTS\n? 'After events'"),
            )
            .unwrap();
            let started = std::time::Instant::now();
            let run = request("POST", "/api/project/run", "0");
            assert!(started.elapsed() < timeout, "{run}");
            assert!(run.contains(r#""forms":[],"waiting":true"#), "{run}");
            assert!(run.contains("Before events"), "{run}");
            assert!(!run.contains("After events"), "{run}");
            request("POST", "/api/run/clear-events", "1");
            let deadline = std::time::Instant::now() + timeout;
            loop {
                let status = request("GET", "/api/run/status", "");
                if status.contains(r#""kind":"text""#) {
                    assert!(status.contains("After events"), "{status}");
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "{status}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn designer_open_returns_data_environment_cursors_and_fields() {
        let temp = TempDir::new("designer-cursors");
        let root = temp.0.join("workspace");
        fs::create_dir_all(root.join("forms")).unwrap();
        fs::create_dir(root.join("Data")).unwrap();
        let (table, _) = dbf::create(&[("ID", b'I', 4, 0), ("NAME", b'C', 20, 0)]).unwrap();
        fs::write(root.join("Data/Clients.DBF"), &table).unwrap();
        fs::write(root.join("Orders.dbf"), table).unwrap();
        let (table, _) = dbf::create(&[("TOTAL", b'N', 10, 2)]).unwrap();
        fs::write(root.join("Data/Orders.dbf"), &table).unwrap();
        fs::write(temp.0.join("outside.dbf"), &table).unwrap();

        let (scx, sct) = forms::starter().unwrap();
        fs::write(root.join("forms/empty.scx"), &scx).unwrap();
        fs::write(root.join("forms/empty.sct"), &sct).unwrap();
        let (mut scx, mut sct, _) =
            forms::append_object(scx, sct, "dataenvironment", "DataEnvironment", "", "").unwrap();
        for (name, properties) in [
            (
                "ClientCursor",
                "Alias = [Clients]\nCursorSource = '..\\data\\clients.dbf'",
            ),
            ("OrderCursor", "CursorSource = Orders"),
            (
                "ExternalCursor",
                "Alias = External\nCursorSource = ../../outside.dbf",
            ),
        ] {
            (scx, sct, _) =
                forms::append_object(scx, sct, "Cursor", name, "DataEnvironment", properties)
                    .unwrap();
        }
        fs::write(root.join("forms/bound.scx"), scx).unwrap();
        fs::write(root.join("forms/bound.sct"), sct).unwrap();

        let (mut pjx, mut pjt) = project::empty_project("demo.pjx", "").unwrap();
        for name in ["forms/bound.scx", "forms/empty.scx"] {
            (pjx, pjt) =
                project::edit(&pjx, &pjt, project::Edit::Add { name, kind: b'K' }).unwrap();
        }
        fs::write(root.join("demo.pjx"), pjx).unwrap();
        fs::write(root.join("demo.pjt"), pjt).unwrap();
        let mut workspace = Workspace::open(Args {
            root: Some(root),
            open: None,
            port: 0,
        })
        .unwrap();

        let server = Server::http((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = server.server_addr().to_ip().unwrap();
        let origin = format!("http://{address}");
        let mut open = |body: &str| {
            let timeout = Duration::from_secs(5);
            let mut stream = TcpStream::connect_timeout(&address, timeout).unwrap();
            stream.set_read_timeout(Some(timeout)).unwrap();
            write!(
                stream,
                "POST /api/designer/open HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nContent-Type: text/plain\r\nX-HeritageWare-Event: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            )
            .unwrap();
            let mut request = server.recv_timeout(timeout).unwrap().unwrap();
            let reply = workspace.route(&mut request, &origin);
            request.respond(reply.into_http()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            response
        };
        let bound = open("0:0");
        assert!(bound.contains(r#"{"id":"1","name":"Form1","objects":["#));
        assert!(bound.ends_with(concat!(
            r#""cursors":[{"alias":"Clients","source":"..\\data\\clients.dbf","fields":["ID","NAME"]},"#,
            r#"{"alias":"Orders","source":"Orders","fields":["TOTAL"]},"#,
            r#"{"alias":"External","source":"../../outside.dbf","fields":[]}]}"#,
        )), "{bound}");
        let empty = open("0:1");
        assert!(empty.ends_with(r#""cursors":[]}"#), "{empty}");
    }

    #[test]
    fn windows_paths_rebase_and_stay_within_the_workspace() {
        let temp = TempDir::new("paths");
        let root = temp.0.canonicalize().unwrap();
        let forms = root.join("Forms");
        let data = root.join("Data");
        fs::create_dir(&forms).unwrap();
        fs::create_dir(&data).unwrap();
        let table = data.join("Items.DBF");
        fs::write(&table, []).unwrap();

        assert_eq!(resolve(&root, &forms, r"..\data\items.dbf"), Some(table));
        assert!(resolve(&root, &forms, r"..\..\elsewhere.dbf").is_none());
        assert!(resolve(&root, &forms, r"C:\data\items.dbf").is_none());
        assert_eq!(
            project_relative(r"D:\Work\Data\items.dbf", r"d:\work\"),
            Some("Data/items.dbf".to_owned())
        );
        assert!(project_relative(r"D:\Workspace\items.dbf", r"d:\work").is_none());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.parent().unwrap(), root.join("Link")).unwrap();
            assert!(resolve(&root, &root, "link").is_none());
        }
    }
}
