//! Loopback HTTP transport for a single explicitly opened form session.

use std::error::Error;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use heritage_foxpro::forms::Object;
use tiny_http::{Header, Method, Request, Response, Server};

use super::form_output::{Live, html_closed, html_live};
use crate::form_engine::runtime::{Action, Move, Session};

const MAX_ACTION_BYTES: usize = 256;
const BROWSER_JS: &str = include_str!("../../ui/web/form_browser.js");

pub(crate) fn serve_form(
    source: crate::application::forms::FormSource,
    port: u16,
    output: &mut impl Write,
    stop: Option<&AtomicBool>,
) -> Result<(), Box<dyn Error>> {
    let mut prepared = crate::application::forms::load(source, true)?;
    let table = prepared
        .binding
        .as_ref()
        .map(|binding| binding.table())
        .transpose()?;
    let input = prepared
        .binding
        .as_ref()
        .zip(table.as_ref())
        .map(|(binding, table)| (binding.alias.as_str(), table));
    let session = Session::open(&mut prepared.controls, input, &prepared.initializers)?;
    serve(port, &prepared.form, session, output, stop)
}

fn serve(
    port: u16,
    form: &Object,
    mut session: Session<'_, '_>,
    output: &mut impl Write,
    stop: Option<&AtomicBool>,
) -> Result<(), Box<dyn Error>> {
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let server = Server::http(address).map_err(io::Error::other)?;
    let authority = server
        .server_addr()
        .to_ip()
        .ok_or("expected a loopback address")?
        .to_string();
    let origin = format!("http://{authority}");
    writeln!(output, "{origin}/")?;
    output.flush()?;
    let mut revision = 0_u64;
    while !stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
        let Some(mut request) = server.recv_timeout(Duration::from_millis(200))? else {
            continue;
        };
        let response = if header(&request, "Host") != Some(&authority) {
            Reply::error(403, "Expected the local form host.")
        } else {
            match (request.method(), request.url()) {
                (&Method::Get, "/") => page(form, &session, revision)?,
                (&Method::Get, "/events.js") => Reply::new(200, "text/javascript", BROWSER_JS),
                (&Method::Post, "/event") => match read_action(&mut request, &origin) {
                    Ok(action) => match session.apply(&action) {
                        Ok(_) => {
                            revision = revision.saturating_add(1);
                            page(form, &session, revision)?
                        }
                        Err(error) => Reply::error(422, &error),
                    },
                    Err(reply) => reply,
                },
                _ => Reply::error(404, "Unknown form route."),
            }
        };
        // A closed browser connection does not close the form session.
        let _ = request.respond(response.into_http());
    }
    Ok(())
}

fn page(form: &Object, session: &Session<'_, '_>, revision: u64) -> io::Result<Reply> {
    let mut body = Vec::new();
    if session.closed() {
        html_closed(revision, &mut body)?;
        return Ok(Reply {
            status: 200,
            kind: "text/html",
            body,
        });
    }
    let controls: Vec<_> = session.controls().iter().collect();
    html_live(
        form,
        &controls,
        session.lists(),
        Live {
            record: session.record(),
            revision,
            click_targets: session.click_targets(),
            has_record_buttons: session.has_record_buttons(),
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
    if let Some(direction) = text.strip_prefix("move:") {
        return Move::parse(direction).map(Action::Move);
    }
    if let Some(control) = text.strip_prefix("click:") {
        return crate::application::forms::control_path(control)
            .then(|| Action::Click(control.to_owned()));
    }
    let (name, index) = text.strip_prefix("select:")?.split_once(':')?;
    if !crate::application::forms::identifier(name)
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
            ("X-Frame-Options", "DENY"),
            ("Referrer-Policy", "no-referrer"),
        ] {
            response
                .add_header(Header::from_bytes(name, value).expect("valid fixed response header"));
        }
        response
    }
}
