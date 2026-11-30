//! Loopback HTTP transport for interactive form groups.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use heritage_foxpro::prg::{FormValue, ProceduralState};
use tiny_http::{Header, Method, Request, Response, Server};

use super::form_output::{Live, html_closed, html_live};
use crate::application::{
    forms::{self, FormSource},
    program::{FormExecution, MAX_ACTIVE_FORMS},
};
use crate::form_engine::runtime::{Action, Move, Session};

const MAX_ACTION_BYTES: usize = 4096;
const BROWSER_JS: &str = include_str!("../../ui/web/form_browser.js");

pub(crate) fn serve_form(
    source: FormSource,
    execution: FormExecution,
    port: u16,
    output: &mut impl Write,
    stop: Option<&AtomicBool>,
) -> Result<(), Box<dyn Error>> {
    let mut group = FormGroup::new(port)?;
    let mut writer = Some(output);
    group
        .pump(
            vec![source],
            execution,
            LoopControl {
                stop,
                clear: None,
                modal: false,
            },
            &mut |_| Err("This form has no project loader.".into()),
            &mut |urls| {
                if let Some(output) = writer.take() {
                    writeln!(
                        output,
                        "{}",
                        urls.first().ok_or_else(|| io::Error::other(
                            "The form closed during initialization."
                        ))?
                    )?;
                    output.flush()?;
                }
                Ok(())
            },
        )
        .map(drop)
}

pub(crate) struct LoopControl<'a> {
    pub stop: Option<&'a AtomicBool>,
    pub clear: Option<&'a AtomicBool>,
    pub modal: bool,
}

struct ActiveForm {
    session: Session,
    revision: u64,
}

pub(crate) struct FormGroup {
    server: Server,
    origin: String,
    authority: String,
    forms: BTreeMap<usize, ActiveForm>,
    next_id: usize,
    execution: Rc<RefCell<FormExecution>>,
}

impl FormGroup {
    pub(crate) fn new(port: u16) -> Result<Self, Box<dyn Error>> {
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        let server = Server::http(address).map_err(io::Error::other)?;
        let authority = server
            .server_addr()
            .to_ip()
            .ok_or("expected a loopback address")?
            .to_string();
        let origin = format!("http://{authority}");
        Ok(Self {
            server,
            origin,
            authority,
            forms: BTreeMap::new(),
            next_id: 0,
            execution: Rc::new(RefCell::new(FormExecution::default())),
        })
    }

    pub(crate) fn urls(&self) -> Vec<String> {
        self.forms
            .keys()
            .map(|&index| {
                if index == 0 {
                    format!("{}/", self.origin)
                } else {
                    format!("{}/forms/{}/", self.origin, index + 1)
                }
            })
            .collect()
    }

    fn modal_form(&self) -> Option<usize> {
        self.forms
            .iter()
            .rev()
            .find_map(|(&id, form)| (form.session.window_type() == 1).then_some(id))
    }

    fn open_pending(
        &mut self,
        sources: Vec<FormSource>,
        resolve: &mut impl FnMut(PathBuf) -> Result<FormSource, Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        let mut pending = VecDeque::from(sources);
        let mut attempts = 0;
        while let Some(source) = pending.pop_front() {
            attempts += 1;
            let reserved = self.forms.len() + pending.len();
            if reserved >= MAX_ACTIVE_FORMS || attempts > MAX_ACTIVE_FORMS {
                return Err("Form group limit exceeded.".into());
            }
            self.execution
                .borrow_mut()
                .set_available_forms(MAX_ACTIVE_FORMS - reserved - 1);
            let session = Session::open(forms::load(source, true)?, Rc::clone(&self.execution));
            let requests = self.execution.borrow_mut().take_forms();
            let session = session?;
            if !session.closed() {
                let id = self.next_id;
                self.next_id = self
                    .next_id
                    .checked_add(1)
                    .ok_or("Form identifier limit exceeded.")?;
                self.forms.insert(
                    id,
                    ActiveForm {
                        session,
                        revision: 0,
                    },
                );
            }
            for path in requests {
                pending.push_back(resolve(path)?);
            }
        }
        Ok(())
    }

    pub(crate) fn pump(
        &mut self,
        sources: Vec<FormSource>,
        execution: FormExecution,
        control: LoopControl<'_>,
        resolve: &mut impl FnMut(PathBuf) -> Result<FormSource, Box<dyn Error>>,
        publish: &mut impl FnMut(Vec<String>) -> io::Result<()>,
    ) -> Result<ProceduralState, Box<dyn Error>> {
        *self.execution.borrow_mut() = execution;
        self.open_pending(sources, resolve)?;
        if !control.modal || self.modal_form().is_some() {
            publish(self.urls())?;
        }
        loop {
            if control
                .stop
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                if control.modal || control.clear.is_some() {
                    return Err("Project event processing was cancelled.".into());
                }
                break;
            }
            if control.modal && self.modal_form().is_none()
                || control
                    .clear
                    .is_some_and(|flag| flag.swap(false, Ordering::AcqRel))
                || control.clear.is_none() && self.forms.is_empty()
            {
                break;
            }
            let Some(mut request) = self.server.recv_timeout(Duration::from_millis(100))? else {
                continue;
            };
            let routes = (self.forms.len(), self.next_id);
            let response = self.route(&mut request, resolve);
            if (self.forms.len(), self.next_id) != routes {
                publish(self.urls())?;
            }
            let response = response.unwrap_or_else(|error| Reply::error(422, &error.to_string()));
            let _ = request.respond(response.into_http());
        }
        Ok(std::mem::take(&mut *self.execution.borrow_mut()).into_procedural())
    }

    fn route(
        &mut self,
        request: &mut Request,
        resolve: &mut impl FnMut(PathBuf) -> Result<FormSource, Box<dyn Error>>,
    ) -> Result<Reply, Box<dyn Error>> {
        if header(request, "Host") != Some(&self.authority) {
            return Ok(Reply::error(403, "Expected the local form host."));
        }
        if request.method() == &Method::Get && request.url() == "/events.js" {
            return Ok(Reply::new(200, "text/javascript", BROWSER_JS));
        }
        let Some((id, path)) = form_route(request.url()) else {
            return Ok(Reply::error(404, "Unknown form route."));
        };
        let modal = self.modal_form();
        let slots = MAX_ACTIVE_FORMS - self.forms.len();
        let Some(form) = self.forms.get_mut(&id) else {
            return Ok(Reply::error(404, "Unknown form."));
        };
        match (request.method(), path) {
            (&Method::Get, "") => {
                form.session.refresh()?;
                Ok(page(&form.session, form.revision)?)
            }
            (&Method::Post, "event") => {
                if modal.is_some_and(|active| active != id) {
                    return Ok(Reply::error(409, "A modal form is active."));
                }
                let action = match read_action(request, &self.origin) {
                    Ok(action) => action,
                    Err(reply) => return Ok(reply),
                };
                self.execution.borrow_mut().set_available_forms(slots);
                let result = form.session.apply(&action);
                let requests = self.execution.borrow_mut().take_forms();
                result?;
                form.revision = form.revision.saturating_add(1);
                let response = page(&form.session, form.revision)?;
                if form.session.closed() {
                    self.forms.remove(&id);
                }
                let sources = requests
                    .into_iter()
                    .map(&mut *resolve)
                    .collect::<Result<Vec<_>, _>>()?;
                self.open_pending(sources, resolve)?;
                Ok(response)
            }
            _ => Ok(Reply::error(404, "Unknown form route.")),
        }
    }
}

fn form_route(path: &str) -> Option<(usize, &str)> {
    let path = path.strip_prefix('/')?;
    if let Some(nested) = path.strip_prefix("forms/") {
        let (number, suffix) = nested.split_once('/')?;
        Some((number.parse::<usize>().ok()?.checked_sub(1)?, suffix))
    } else {
        Some((0, path))
    }
}

fn closed_page(revision: u64) -> io::Result<Reply> {
    let mut body = Vec::new();
    html_closed(revision, &mut body)?;
    Ok(Reply {
        status: 200,
        kind: "text/html",
        body,
    })
}

fn page(session: &Session, revision: u64) -> io::Result<Reply> {
    if session.closed() {
        return closed_page(revision);
    }
    let mut body = Vec::new();
    let controls: Vec<_> = session.controls().iter().collect();
    html_live(
        session.form(),
        &controls,
        session.lists(),
        Live {
            record: session.record(),
            window_type: session.window_type(),
            revision,
            grids: &session.grids(),
            trees: session.trees(),
            click_targets: session.click_targets(),
            has_record_buttons: session.has_record_buttons(),
            program_output: session.output(),
        },
        &mut body,
    )?;
    Ok(Reply {
        status: 200,
        kind: "text/html",
        body,
    })
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    let mut values = request
        .headers()
        .iter()
        .filter(|header| header.field.equiv(name));
    let first = values.next()?;
    values.next().is_none().then(|| first.value.as_str())
}

fn read_action(request: &mut Request, origin: &str) -> Result<Action, Reply> {
    if header(request, "Origin") != Some(origin)
        || header(request, "X-HeritageWare-Event") != Some("1")
    {
        return Err(Reply::error(403, "Expected a same-origin form action."));
    }
    if !header(request, "Content-Type").is_some_and(|kind| {
        kind.split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/plain"))
    }) || request.headers().iter().any(|header| {
        ["Expect", "Upgrade", "Transfer-Encoding"]
            .iter()
            .any(|name| header.field.equiv(name))
    }) {
        return Err(Reply::error(400, "Expected a plain-text action."));
    }
    let length = request
        .body_length()
        .filter(|size| *size > 0 && *size <= MAX_ACTION_BYTES)
        .ok_or_else(|| Reply::error(400, "Invalid form action length."))?;
    let mut body = vec![0; length];
    request
        .as_reader()
        .read_exact(&mut body)
        .map_err(|_| Reply::error(400, "Could not read the form action."))?;
    std::str::from_utf8(&body)
        .ok()
        .and_then(parse_action)
        .ok_or_else(|| Reply::error(400, "Unknown form action."))
}

fn parse_action(text: &str) -> Option<Action> {
    if text == "close" {
        return Some(Action::Close);
    }
    if let Some(direction) = text.strip_prefix("move:") {
        return Move::parse(direction).map(Action::Move);
    }
    if let Some(control) = text.strip_prefix("click:") {
        return forms::control_path(control).then(|| Action::Click(control.to_owned()));
    }
    if let Some(input) = text.strip_prefix("text:") {
        let (name, value) = input.split_once(':')?;
        return forms::control_path(name)
            .then(|| Action::Input(name.to_owned(), FormValue::Character(value.into())));
    }
    if let Some(input) = text.strip_prefix("input:") {
        let (name, value) = input.split_once(':')?;
        if !forms::control_path(name) {
            return None;
        }
        let value = match value {
            ".T." => FormValue::Logical(true),
            ".F." => FormValue::Logical(false),
            value => FormValue::Number(
                value
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())?,
            ),
        };
        return Some(Action::Input(name.to_owned(), value));
    }
    let (name, index) = text.strip_prefix("select:")?.split_once(':')?;
    if !forms::control_path(name)
        || index.is_empty()
        || !index.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(Action::Select(name.to_owned(), index.parse().ok()?))
}

struct Reply {
    status: u16,
    kind: &'static str,
    body: Vec<u8>,
}

impl Reply {
    fn new(status: u16, kind: &'static str, body: &str) -> Self {
        Self {
            status,
            kind,
            body: body.as_bytes().to_vec(),
        }
    }

    fn error(status: u16, message: &str) -> Self {
        Self::new(status, "text/plain", message)
    }

    fn into_http(self) -> Response<io::Cursor<Vec<u8>>> {
        let mut response = Response::from_data(self.body).with_status_code(self.status);
        let content_type = format!("{}; charset=utf-8", self.kind);
        for (name, value) in [
            ("Content-Type", content_type.as_str()),
            ("Cache-Control", "no-store"),
            ("X-Content-Type-Options", "nosniff"),
            (
                "Content-Security-Policy",
                "frame-ancestors 'self' http://127.0.0.1:*",
            ),
            ("Referrer-Policy", "no-referrer"),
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
    use heritage_foxpro::forms::Object;
    use heritage_foxpro::prg::{FormHost, FormObject};

    fn object(class: &str, name: &str, parent: &str) -> Object {
        Object {
            class: class.into(),
            base_class: class.into(),
            name: name.into(),
            parent: parent.into(),
            class_location: String::new(),
            include_file: String::new(),
            properties: Default::default(),
            methods: String::new(),
            inherited_methods: Vec::new(),
        }
    }

    #[test]
    fn parsed_text_and_click_update_a_live_session_and_close_it() {
        let mut session = Session::open(
            forms::LoadedForm {
                form: object("form", "Demo", ""),
                formset: None,
                source_path: None,
                controls: vec![
                    object("textbox", "Text1", "Demo"),
                    object("commandbutton", "Command1", "Demo"),
                ],
                bindings: Vec::new(),
                initial_alias: None,
                initializers: Vec::new(),
                classes: Default::default(),
            },
            Rc::new(RefCell::new(FormExecution::default())),
        )
        .unwrap();
        let textbox = session.child(FormObject::ROOT, "Text1").unwrap();
        for (action, expected) in [
            ("text:Text1:Hello World", "Hello World"),
            ("text:Text1:café: first\nsecond", "café: first\nsecond"),
            ("text:Text1:", ""),
        ] {
            session.apply(&parse_action(action).unwrap()).unwrap();
            assert!(matches!(
                session.property(textbox, "Value").unwrap(),
                FormValue::Character(value) if &*value == expected
            ));
        }
        let click = parse_action("click:Command1").unwrap();
        assert_eq!(session.apply(&click).unwrap(), "click:Command1");
        assert!(
            String::from_utf8(page(&session, 4).unwrap().body)
                .unwrap()
                .contains(" data-form-close")
        );
        session.apply(&parse_action("close").unwrap()).unwrap();
        assert!(session.closed());
        assert!(
            String::from_utf8(page(&session, 5).unwrap().body)
                .unwrap()
                .contains(" data-form-closed")
        );
    }

    #[test]
    fn response_allows_only_same_origin_and_loopback_frame_ancestors() {
        let response = Reply::new(200, "text/html", "").into_http();
        assert_eq!(
            response
                .headers()
                .iter()
                .find(|header| header.field.equiv("Content-Security-Policy"))
                .map(|header| header.value.as_str()),
            Some("frame-ancestors 'self' http://127.0.0.1:*")
        );
        assert!(
            !response
                .headers()
                .iter()
                .any(|header| header.field.equiv("X-Frame-Options"))
        );
    }
}
