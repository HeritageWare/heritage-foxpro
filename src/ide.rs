//! Project workspace and loopback transport for the desktop shell.

use std::error::Error;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use heritage_foxpro::{dbf, prg, project, text::decode_windows_1252};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::{
    MAX_DBF_BYTES, MAX_PRG_BYTES, QueryArgs, execute_query, form_cli, form_events, inspect,
    read_input, scoped_path,
};

const MAX_PROJECT_BYTES: usize = 32 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

pub struct Args {
    root: Option<PathBuf>,
    open: Option<PathBuf>,
}

impl Args {
    pub fn parse(options: &[OsString]) -> Option<Self> {
        if options.is_empty() {
            return Some(Self {
                root: None,
                open: None,
            });
        }
        let (pairs, remainder) = options.as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        let mut root = None;
        let mut open = None;
        for [option, value] in pairs {
            match option.to_str()? {
                "--root" if root.is_none() => root = Some(PathBuf::from(value)),
                "--open" if open.is_none() => open = Some(PathBuf::from(value)),
                _ => return None,
            }
        }
        Some(Self {
            root: Some(root?),
            open,
        })
    }
}

pub fn serve(args: Args, output: &mut impl Write) -> Result<(), Box<dyn Error>> {
    let mut workspace = Workspace::open(args)?;
    let server =
        Server::http(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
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
    projects: Vec<PathBuf>,
    selected: Option<usize>,
    loaded: Option<(usize, LoadedProject)>,
    session: Option<FormSession>,
    designer: Option<crate::form_designer::Designer>,
    next_designer: u64,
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
            projects,
            selected,
            loaded: None,
            session: None,
            designer: None,
            next_designer: 0,
            command: prg::CommandSession::default(),
            command_count: 0,
        })
    }

    fn route(&mut self, request: &mut Request, origin: &str) -> Reply {
        let (route, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
        let result = match (request.method(), route) {
            (&Method::Get, "/") => return Reply::new("text/html", include_str!("ide.html")),
            (&Method::Get, "/designer.js") => {
                return Reply::new("text/javascript", include_str!("designer.js"));
            }
            (&Method::Get, "/menus.js") => {
                return Reply::new("text/javascript", include_str!("menus.js"));
            }
            (&Method::Get, "/menu-catalog.json") => {
                return Reply::new("application/json", include_str!("menu-catalog.json"));
            }
            (&Method::Get, "/ide.css") => return Reply::new("text/css", include_str!("ide.css")),
            (&Method::Get, "/ide.js") => {
                return Reply::new("text/javascript", include_str!("ide.js"));
            }
            (&Method::Get, "/api/projects") => {
                return Reply::new("application/json", self.catalog());
            }
            (&Method::Get, "/api/browse") => {
                let Some((asset, start)) = query.rsplit_once("&start=") else {
                    return Reply::error(400, "Missing Browse page.");
                };
                let (Some((project, Some(asset))), Ok(start)) =
                    (request_ids(asset, true), start.parse())
                else {
                    return Reply::error(400, "Invalid Browse selection.");
                };
                self.browse(project, asset, start)
            }
            (&Method::Get, "/api/project" | "/api/asset" | "/preview") => {
                let Some(ids) = request_ids(query, route != "/api/project") else {
                    return Reply::error(400, "Invalid project or member ID.");
                };
                self.inspect_asset(route, ids)
            }
            (&Method::Post, "/api/designer/open") => match run_ids(request, origin) {
                Ok((project, asset)) => self.open_designer(project, asset),
                Err(reply) => return reply,
            },
            (&Method::Post, "/api/designer/save") => match action_body(request, origin, 65536) {
                Ok(body) => self.save_designer(&body),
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
            (&Method::Post, "/api/run") => match run_ids(request, origin) {
                Ok((project, asset)) => self.run_member(project, asset),
                Err(reply) => return reply,
            },
            _ => return Reply::error(404, "Unknown workspace route."),
        };
        result.unwrap_or_else(|error| Reply::error(422, error.to_string()))
    }

    fn open_designer(&mut self, project: usize, asset: usize) -> Result<Reply, Box<dyn Error>> {
        self.load(project)?;
        let member = self
            .loaded
            .as_ref()
            .ok_or("No project open.")?
            .1
            .member(asset)?;
        if member.view() != "form" {
            return Err("Select a form to modify.".into());
        }
        self.next_designer = self
            .next_designer
            .checked_add(1)
            .ok_or("Designer ID limit reached.")?;
        let path = member.path(&self.root)?;
        let designer = crate::form_designer::Designer::open(&self.root, path, self.next_designer)?;
        let reply = Reply::new("application/json", designer.describe()?);
        self.designer = Some(designer);
        Ok(reply)
    }

    fn save_designer(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let designer = self
            .designer
            .as_mut()
            .ok_or("No form is open in the designer.")?;
        designer.save(&self.root, body)?;
        Ok(Reply::new("application/json", designer.describe()?))
    }

    fn command(&mut self, source: &str) -> Result<Reply, Box<dyn Error>> {
        if self.command_count >= 512 {
            return Err("Command Window session limit reached. Reopen the workspace to start a new session.".into());
        }
        self.command_count += 1;
        let mut output = BoundedOutput::default();
        let diagnostic = self
            .command
            .execute(source, &mut output)
            .err()
            .map(|error| error.to_string());
        let text = output.string()?;
        let diagnostic = diagnostic
            .as_deref()
            .map_or_else(|| "null".to_owned(), json);
        Ok(Reply::new(
            "application/json",
            format!(r#"{{"output":{},"error":{diagnostic}}}"#, json(&text)),
        ))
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
        write!(response, r#"],"selected":{selected}}}"#).unwrap();
        response
    }

    fn load(&mut self, id: usize) -> Result<(), Box<dyn Error>> {
        if self
            .loaded
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            return Ok(());
        }
        let path = self.projects.get(id).ok_or("Unknown project ID.")?;
        let memo = sidecar(&self.root, path, "pjt").ok_or("Missing project memo file (.pjt).")?;
        let table = read_input(&scoped_path(path, Some(&self.root))?, MAX_PROJECT_BYTES)?;
        let memo = read_input(&memo, MAX_PROJECT_BYTES)?;
        let project = project::parse(&table, &memo)?;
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
            let args = loaded.form_args(&self.root, &path, false)?;
            let mut output = BoundedOutput::default();
            form_cli::execute(args, &mut output)?;
            return Ok(Reply::new("text/html", output.string()?));
        }
        let text = match member.view() {
            "source" => decode_windows_1252(&read_input(&path, MAX_PRG_BYTES)?),
            "table" => {
                let input = read_input(&path, MAX_DBF_BYTES)?;
                let mut output = BoundedOutput::default();
                inspect(&dbf::Table::parse(&input)?, &mut output)?;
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
        let input = read_input(&path, MAX_DBF_BYTES)?;
        let table = dbf::Table::parse(&input)?;
        let total = table.record_count;
        if start > 0 && (start >= total || !start.is_multiple_of(PAGE_SIZE)) {
            return Err("The requested Browse page is outside the table.".into());
        }
        let mut output = BoundedOutput::default();
        crate::rows_page(&table, false, start, PAGE_SIZE, &mut output)?;
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"start":{start},"total":{total},"pageSize":{PAGE_SIZE},"text":{}}}"#,
                json(&output.string()?)
            ),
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
        let mut output = BoundedOutput::default();
        let form = if has_extension(&path, "scx") {
            Some(path)
        } else if has_extension(&path, "prg") {
            let mut program = ProjectProgram {
                root: &self.root,
                directory: &loaded.directory,
                stack: Vec::new(),
                invocations_left: 64,
                source_bytes_left: 4 * MAX_PRG_BYTES,
                form: None,
            };
            program.run(path, &mut output)?;
            program.form
        } else if has_extension(&path, "qpr") {
            execute_query(loaded.query_args(path), &mut output, Some(&self.root))?;
            None
        } else {
            return Err("No runtime entry point for this member type.".into());
        };
        let text = output.string()?;
        let (kind, result, program_output) = if let Some(path) = form {
            let args = loaded.form_args(&self.root, &path, true)?;
            let (session, address) = FormSession::start(args)?;
            self.session = Some(session);
            ("url", address, text)
        } else {
            ("text", text, String::new())
        };
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"kind":"{kind}","output":{},"programOutput":{}}}"#,
                json(&result),
                json(&program_output)
            ),
        ))
    }
}

struct ProjectProgram<'a> {
    root: &'a Path,
    directory: &'a Path,
    stack: Vec<PathBuf>,
    invocations_left: usize,
    source_bytes_left: usize,
    form: Option<PathBuf>,
}

impl ProjectProgram<'_> {
    fn run(&mut self, path: PathBuf, output: &mut dyn Write) -> Result<(), String> {
        if self.stack.len() == 8 || self.stack.contains(&path) {
            return Err("Recursive project program or call depth limit reached.".into());
        }
        self.invocations_left = self
            .invocations_left
            .checked_sub(1)
            .ok_or("Project program invocation limit reached.")?;
        let source = read_input(&path, self.source_bytes_left.min(MAX_PRG_BYTES))
            .map_err(|error| error.to_string())?;
        self.source_bytes_left -= source.len();
        self.stack.push(path);
        let result = prg::run_in_project(&decode_windows_1252(&source), self, output)
            .map_err(|error| error.to_string());
        self.stack.pop();
        result
    }

    fn resolve(&self, operand: &str, extension: &str) -> Result<PathBuf, String> {
        let name = operand.rsplit(['\\', '/']).next().unwrap_or("");
        if name.is_empty() || matches!(name, "." | "..") || operand.len() > 1024 {
            return Err("Invalid project file name.".into());
        }
        let mut file = operand.to_owned();
        if Path::new(name).extension().is_none() {
            file.push('.');
            file.push_str(extension);
        } else if !has_extension(Path::new(name), extension) {
            return Err(format!("Expected a .{extension} project file."));
        }
        let caller = self
            .stack
            .last()
            .and_then(|path| path.parent())
            .unwrap_or(self.directory);
        [self.directory, caller]
            .into_iter()
            .find_map(|directory| {
                resolve(self.root, directory, &file).filter(|path| path.is_file())
            })
            .ok_or_else(|| format!("Project file {file} was not found inside the selected folder."))
    }
}

impl prg::ProjectHost for ProjectProgram<'_> {
    fn execute(
        &mut self,
        command: prg::ProjectCommand<'_>,
        output: &mut dyn Write,
    ) -> Result<(), String> {
        match command {
            prg::ProjectCommand::Do(target) => self.run(self.resolve(target, "prg")?, output),
            prg::ProjectCommand::DoForm(target) => {
                if self.form.is_some() {
                    return Err("Project startup supports one form.".into());
                }
                self.form = Some(self.resolve(target, "scx")?);
                Ok(())
            }
            prg::ProjectCommand::ReadEvents if self.stack.len() == 1 && self.form.is_some() => {
                Ok(())
            }
            prg::ProjectCommand::ReadEvents => {
                Err("READ EVENTS requires a form launched by the entry program.".into())
            }
        }
    }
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

    fn query_args(&self, source: PathBuf) -> QueryArgs {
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
        QueryArgs {
            directory: database_path
                .and_then(Path::parent)
                .unwrap_or(parent)
                .to_owned(),
            database: database_path
                .and_then(Path::file_stem)
                .and_then(|name| name.to_str())
                .map(str::to_owned),
            source,
            html: false,
        }
    }

    fn form_args(
        &self,
        root: &Path,
        path: &Path,
        live: bool,
    ) -> Result<form_cli::Args, Box<dyn Error>> {
        let objects = form_cli::load_pair(path, "scx", "sct", live, Some(root))?;
        let mut options = Vec::new();
        let mut libraries = Vec::new();
        self.form_libraries(root, path, &objects, &mut libraries)?;
        for library in libraries {
            options.extend(["--library".into(), library.into_os_string()]);
        }
        if live {
            if let Some(binding) = form_binding(root, path, &objects)? {
                options.extend(["--table".into(), binding.into()]);
            }
            for object in objects
                .iter()
                .filter(|object| object.base_class.eq_ignore_ascii_case("combobox"))
            {
                if form_events::handler(&object.methods, "init").is_ok_and(|body| body.is_some()) {
                    options.extend(["--init".into(), object.name.clone().into()]);
                }
            }
        }
        let mode = if live { "serve" } else { "render" };
        let mut args = form_cli::Args::parse(path.as_os_str(), &options, mode)
            .ok_or("Unsupported form options.")?;
        args.project_root = Some(root.to_owned());
        Ok(args)
    }

    fn form_libraries(
        &self,
        root: &Path,
        owner: &Path,
        objects: &[heritage_foxpro::forms::Object],
        libraries: &mut Vec<PathBuf>,
    ) -> Result<(), Box<dyn Error>> {
        for location in objects
            .iter()
            .map(|object| object.class_location.as_str())
            .filter(|location| !location.is_empty())
        {
            let parent = owner.parent().ok_or("Missing form folder.")?;
            let name = location.rsplit(['\\', '/']).next().unwrap_or(location);
            let library = resolve(root, parent, location)
                .or_else(|| {
                    let mut matches = self
                        .members
                        .iter()
                        .filter_map(|member| member.file.as_ref())
                        .filter(|path| {
                            path.file_name()
                                .and_then(|file| file.to_str())
                                .is_some_and(|file| file.eq_ignore_ascii_case(name))
                        });
                    let first = matches.next()?;
                    matches.all(|path| path == first).then(|| first.clone())
                })
                .ok_or_else(|| format!("Missing class library {name}."))?;
            if libraries.contains(&library) {
                continue;
            }
            if libraries.len() == 16 {
                return Err("Form class library limit exceeded.".into());
            }
            let definitions = form_cli::load_pair(&library, "vcx", "vct", false, Some(root))?;
            libraries.push(library.clone());
            self.form_libraries(root, &library, &definitions, libraries)?;
        }
        Ok(())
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
            b'P' | b'A' => "Code",
            _ => "Other",
        }
    }

    fn kind(&self) -> String {
        match self.entry.kind {
            b'K' => "Forms",
            b'P' => "Programs",
            b'Q' => "Queries",
            b'V' => "Class Libraries",
            b'd' => "Databases",
            b'D' => "Tables",
            b'R' => "Reports",
            b'B' => "Labels",
            b'M' => "Menus",
            b'T' => "Text Files",
            _ => "Other Files",
        }
        .into()
    }
}

fn form_binding(
    root: &Path,
    form: &Path,
    objects: &[heritage_foxpro::forms::Object],
) -> Result<Option<String>, Box<dyn Error>> {
    let mut cursors = objects
        .iter()
        .filter(|object| object.base_class.eq_ignore_ascii_case("cursor"));
    let Some(cursor) = cursors.next() else {
        return Ok(None);
    };
    if cursors.next().is_some() {
        return Err("This runtime supports one form data cursor.".into());
    }
    let property = |key: &str| {
        cursor.properties.get(key).and_then(|value| {
            let value = value.trim();
            value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .or_else(|| {
                    value
                        .strip_prefix('\'')
                        .and_then(|value| value.strip_suffix('\''))
                })
        })
    };
    let alias = property("alias").ok_or("Expected a literal data cursor alias.")?;
    let source = property("cursorsource").ok_or("Expected a literal data cursor source.")?;
    if !form_cli::identifier(alias) {
        return Err("Unsupported alias for the form data cursor.".into());
    }
    let directory = form.parent().ok_or("Missing form folder.")?;
    let database = cursor
        .properties
        .get("database")
        .map(|value| property("database").unwrap_or_else(|| value.trim()));
    let table_directory = if let Some(database) = database.filter(|database| !database.is_empty()) {
        let database = resolve(root, directory, database)
            .filter(|path| path.is_file())
            .ok_or("Missing form database.")?;
        database
            .parent()
            .ok_or("Missing form database folder.")?
            .to_owned()
    } else {
        directory.to_owned()
    };
    let filename = if has_extension(Path::new(source), "dbf") {
        source.to_owned()
    } else {
        format!("{source}.dbf")
    };
    let table = resolve(root, &table_directory, &filename)
        .filter(|path| path.is_file())
        .ok_or("Missing DBF for the form data cursor.")?;
    Ok(Some(format!(
        "{alias}={}",
        table.to_str().ok_or("Expected a UTF-8 DBF path.")?
    )))
}

fn discover(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut pending = vec![(root.to_owned(), 0)];
    let mut scanned = 0;
    while let Some((folder, depth)) = pending.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            scanned += 1;
            if scanned > 50_000 || paths.len() >= 512 {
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

fn project_relative(name: &str, home: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    if !name.starts_with('/') && !name.contains(':') {
        return Some(name);
    }
    let home = home.replace('\\', "/");
    let home = home.trim_end_matches('/');
    if home.is_empty() || !name.get(..home.len())?.eq_ignore_ascii_case(home) {
        return None;
    }
    Some(name.get(home.len()..)?.strip_prefix('/')?.to_owned())
}

fn resolve(root: &Path, directory: &Path, stored: &str) -> Option<PathBuf> {
    if stored.is_empty() || stored.starts_with(['\\', '/']) || stored.contains([':', '\0']) {
        return None;
    }
    let mut current = scoped_path(directory, Some(root)).ok()?;
    for part in stored.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                if current == root || !current.pop() {
                    return None;
                }
            }
            name => {
                let mut matches =
                    fs::read_dir(&current)
                        .ok()?
                        .filter_map(Result::ok)
                        .filter(|entry| {
                            entry
                                .file_name()
                                .to_str()
                                .is_some_and(|file| file.eq_ignore_ascii_case(name))
                        });
                let entry = matches.next()?;
                if matches.next().is_some() || entry.file_type().ok()?.is_symlink() {
                    return None;
                }
                current = scoped_path(&entry.path(), Some(root)).ok()?;
            }
        }
    }
    Some(current)
}

pub(crate) fn sidecar(root: &Path, primary: &Path, extension: &str) -> Option<PathBuf> {
    let sibling = primary.with_extension(extension);
    resolve(root, primary.parent()?, sibling.file_name()?.to_str()?).filter(|path| path.is_file())
}

fn has_extension(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(expected))
}

struct FormSession {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FormSession {
    fn start(args: form_cli::Args) -> Result<(Self, String), Box<dyn Error>> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let (sender, receiver) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("foxpro-form".into())
            .spawn(move || {
                let mut output = SessionAddress {
                    bytes: Vec::new(),
                    sender: Some(sender),
                };
                let result = form_cli::execute_with_session(args, &mut output, Some(&thread_stop));
                if let (Err(error), Some(sender)) = (result, output.sender.take()) {
                    let _ = sender.send(Err(error.to_string()));
                }
            })?;
        let session = Self {
            stop,
            thread: Some(thread),
        };
        let address = receiver.recv_timeout(Duration::from_secs(10))??;
        Ok((session, address))
    }
}

impl Drop for FormSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take().filter(|thread| thread.is_finished()) {
            let _ = thread.join();
        }
    }
}

struct SessionAddress {
    bytes: Vec<u8>,
    sender: Option<mpsc::SyncSender<Result<String, String>>>,
}

impl Write for SessionAddress {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(sender) = self.sender.take() {
            let address =
                String::from_utf8(std::mem::take(&mut self.bytes)).map_err(io::Error::other)?;
            sender
                .send(Ok(address.trim_end().to_owned()))
                .map_err(io::Error::other)?;
        }
        Ok(())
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
                "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; frame-src 'self'; frame-ancestors 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'",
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

    #[test]
    fn windows_paths_rebase_and_stay_within_the_workspace() {
        let root =
            std::env::temp_dir().join(format!("heritage-foxpro-paths-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        struct RemoveOnDrop(PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = RemoveOnDrop(root.clone());
        let root = root.canonicalize().unwrap();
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
