//! Pause the interpreter between AST statements while retaining the live frames.

use std::collections::{BTreeSet, HashSet};
use std::io::{self, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use crate::data_session::DataSession;

use super::report::display_value;
use super::syntax::{self, Expr, ExprKind, Function, SessionFunction, Value};
use super::{CommandSession, Error, Flow, ProjectHost, Runtime, preprocessor};

const MAX_ITEMS: usize = 256;
const MAX_WATCH_BYTES: usize = 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

pub struct Debugger {
    actions: mpsc::Sender<Action>,
    snapshots: mpsc::Receiver<Snapshot>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub struct Frame {
    pub routine: String,
    pub file: String,
    pub line: usize,
}

pub struct Snapshot {
    pub status: &'static str,
    pub source: Arc<str>,
    pub stack: Vec<Frame>,
    pub breakpoints: Vec<usize>,
    pub locals: Vec<(String, String, &'static str)>,
    pub watches: Vec<(String, String)>,
    pub output: String,
    pub error: Option<String>,
}

pub enum Action {
    Into,
    Over,
    Resume,
    Cancel,
    Toggle(usize),
    AddWatch(String),
    RemoveWatch(String),
}

impl Debugger {
    pub fn start(
        source: String,
        file: String,
        breakpoints: BTreeSet<usize>,
        data: DataSession,
        host: impl FnOnce() -> Box<dyn ProjectHost> + Send + 'static,
    ) -> Result<(Self, Snapshot), String> {
        if breakpoints.len() > MAX_ITEMS || breakpoints.contains(&0) {
            return Err("Invalid debugger breakpoints.".into());
        }
        let (send_action, actions) = mpsc::channel();
        let (snapshots, receive_snapshot) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("heritage-foxpro-debugger".into())
            .spawn(move || {
                let mut host = host();
                let mut session = CommandSession {
                    program_name: Arc::from(file.as_str()),
                    data,
                    ..CommandSession::default()
                };
                let mut output = DebugOutput::default();
                let initial = if breakpoints.is_empty() {
                    Pause::Next
                } else {
                    Pause::Breakpoints
                };
                let mut control = Some(Control {
                    actions,
                    snapshots,
                    breakpoints,
                    output: output.clone(),
                    watches: BTreeSet::new(),
                    pause: initial,
                    stack: Vec::new(),
                    current: Frame {
                        routine: "main".into(),
                        file: file.clone(),
                        line: 1,
                    },
                    root_file: file,
                    root_source: source.as_str().into(),
                    cancelled: false,
                });
                let expanded =
                    preprocessor::preprocess(&source, &session.program_name, Some(&mut *host));
                let result = expanded.and_then(|expanded| {
                    let program =
                        syntax::parse_for_session(&expanded, session.data.database().is_some())?;
                    session.with_runtime(
                        &expanded,
                        &program,
                        Some(&mut *host),
                        None,
                        &mut output,
                        None,
                        |runtime| {
                            runtime.debug = control.take();
                            let result = runtime.block(&program.main).and_then(|flow| match flow {
                                Flow::Next | Flow::Return(_) => Ok(()),
                                _ => Err(Error::new(1, "loop control outside a loop")),
                            });
                            let control = runtime.debug.take().expect("active debugger");
                            let error = result.err().filter(|_| !control.cancelled);
                            let snapshot = control.snapshot(
                                runtime,
                                if error.is_some() { "error" } else { "finished" },
                                error,
                            );
                            let _ = control.snapshots.send(snapshot);
                            Ok(())
                        },
                    )
                });
                if let Err(error) = result
                    && let Some(control) = control
                {
                    let mut frame = control.current;
                    frame.line = error.line();
                    let _ = control.snapshots.send(Snapshot {
                        status: "error",
                        source: control.root_source,
                        stack: vec![frame],
                        breakpoints: control.breakpoints.into_iter().collect(),
                        locals: Vec::new(),
                        watches: Vec::new(),
                        output: output.text(),
                        error: Some(error.to_string()),
                    });
                }
            })
            .map_err(|err| err.to_string())?;
        let mut debugger = Self {
            actions: send_action,
            snapshots: receive_snapshot,
            worker: Some(worker),
        };
        let snapshot = debugger.receive()?;
        Ok((debugger, snapshot))
    }

    pub fn action(&mut self, action: Action) -> Result<Snapshot, String> {
        if let Action::AddWatch(value) | Action::RemoveWatch(value) = &action
            && (value.is_empty() || value.len() > MAX_WATCH_BYTES)
        {
            return Err("Invalid watch expression.".into());
        }
        if matches!(action, Action::Toggle(0)) {
            return Err("Invalid breakpoint line.".into());
        }
        self.actions
            .send(action)
            .map_err(|_| "Debugger session has ended.")?;
        self.receive()
    }

    fn receive(&mut self) -> Result<Snapshot, String> {
        let snapshot = self
            .snapshots
            .recv()
            .map_err(|_| "Debugger session ended unexpectedly.")?;
        if snapshot.status != "paused" {
            self.join();
        }
        Ok(snapshot)
    }

    fn join(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Debugger {
    fn drop(&mut self) {
        let _ = self.actions.send(Action::Cancel);
        self.join();
    }
}

enum Pause {
    Next,
    Over(usize),
    Breakpoints,
}

pub(super) struct Control {
    actions: mpsc::Receiver<Action>,
    snapshots: mpsc::SyncSender<Snapshot>,
    breakpoints: BTreeSet<usize>,
    output: DebugOutput,
    watches: BTreeSet<String>,
    pause: Pause,
    stack: Vec<Frame>,
    current: Frame,
    root_source: Arc<str>,
    root_file: String,
    cancelled: bool,
}

impl Control {
    pub(super) fn enter(&mut self) {
        self.stack.push(self.current.clone());
    }

    pub(super) fn leave(&mut self) {
        self.current = self.stack.pop().expect("debug routine frame");
    }

    fn snapshot(
        &self,
        runtime: &mut Runtime<'_, '_, '_>,
        status: &'static str,
        error: Option<Error>,
    ) -> Snapshot {
        let mut locals = runtime
            .variables
            .iter()
            .chain(&runtime.inherited)
            .map(|(name, variable)| (name.to_ascii_lowercase(), variable.value.borrow().clone()))
            .collect::<Vec<_>>();
        locals.sort_by(|(left, _), (right, _)| left.cmp(right));
        locals.dedup_by(|(left, _), (right, _)| left == right);
        let locals = locals
            .into_iter()
            .take(MAX_ITEMS)
            .map(|(name, value)| (name, rendered(&value), kind(&value)))
            .collect();
        let budget = (runtime.steps_left, runtime.string_work_left);
        let watches = self
            .watches
            .iter()
            .map(|source| {
                let value = syntax::parse_expression(source, &HashSet::new())
                    .and_then(|expr| {
                        if !read_only(&expr) {
                            return Err(Error::new(1, "watch expressions must be read-only"));
                        }
                        runtime.eval(&expr)
                    })
                    .map_or_else(|err| err.message().to_owned(), |value| rendered(&value));
                (source.clone(), value)
            })
            .collect();
        (runtime.steps_left, runtime.string_work_left) = budget;
        let mut current = self.current.clone();
        if let Some(error) = &error {
            current.line = error.line();
        }
        let same_file = current.file == self.root_file;
        let source = if same_file {
            Arc::clone(&self.root_source)
        } else {
            Arc::clone(&runtime.program.source)
        };
        let stack = std::iter::once(current)
            .chain(self.stack.iter().rev().cloned())
            .collect();
        Snapshot {
            status,
            source,
            stack,
            breakpoints: self.breakpoints.iter().copied().collect(),
            locals,
            watches,
            output: self.output.text(),
            error: error.map(|err| err.to_string()),
        }
    }
}

impl Runtime<'_, '_, '_> {
    pub(super) fn debug_before(&mut self, line: usize) -> Result<(), Error> {
        let Some(mut control) = self.debug.take() else {
            return Ok(());
        };
        control.current = Frame {
            routine: if self.callers.is_empty() {
                "main".into()
            } else {
                self.procedure.to_ascii_lowercase()
            },
            file: self.program.name.to_string(),
            line,
        };
        let depth = control.stack.len();
        let pause = control.breakpoints.contains(&line)
            || matches!(control.pause, Pause::Next)
            || matches!(control.pause, Pause::Over(limit) if depth <= limit);
        if pause && !control.cancelled {
            loop {
                let snapshot = control.snapshot(self, "paused", None);
                if control.snapshots.send(snapshot).is_err() {
                    control.cancelled = true;
                    break;
                }
                match control.actions.recv() {
                    Ok(Action::Into) => {
                        control.pause = Pause::Next;
                        break;
                    }
                    Ok(Action::Over) => {
                        control.pause = Pause::Over(depth);
                        break;
                    }
                    Ok(Action::Resume) => {
                        control.pause = Pause::Breakpoints;
                        break;
                    }
                    Ok(Action::Cancel) | Err(_) => {
                        control.cancelled = true;
                        break;
                    }
                    Ok(Action::Toggle(line)) => {
                        if !control.breakpoints.remove(&line)
                            && control.breakpoints.len() < MAX_ITEMS
                        {
                            control.breakpoints.insert(line);
                        }
                    }
                    Ok(Action::AddWatch(expr)) => {
                        if control.watches.len() < MAX_ITEMS {
                            control.watches.insert(expr);
                        }
                    }
                    Ok(Action::RemoveWatch(expr)) => {
                        control.watches.remove(&expr);
                    }
                }
            }
        }
        let cancelled = control.cancelled;
        self.debug = Some(control);
        if cancelled {
            Err(Error::new(line, "debugger cancelled"))
        } else {
            Ok(())
        }
    }
}

pub(super) fn read_only(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Variable(_) | ExprKind::MemoryVariable(_) => true,
        ExprKind::Unary(_, value)
        | ExprKind::Property(value, _)
        | ExprKind::Cast(value, _)
        | ExprKind::Grouped(value) => read_only(value),
        ExprKind::Builtin(name, args) => {
            super::standard_functions::read_only(name) && args.iter().all(read_only)
        }
        ExprKind::ArrayIndex(_, args) => args.iter().all(read_only),
        ExprKind::Binary(_, left, right) => read_only(left) && read_only(right),
        ExprKind::Call(function, args) => {
            matches!(
                function,
                Function::Len
                    | Function::Asc
                    | Function::Chr
                    | Function::Cpconvert
                    | Function::Upper
                    | Function::Lower
                    | Function::Alltrim
                    | Function::Ltrim
                    | Function::Rtrim
                    | Function::Val
                    | Function::Isnull
                    | Function::Nvl
                    | Function::Iif
                    | Function::Abs
                    | Function::Int
                    | Function::Empty
                    | Function::Alias
                    | Function::Used
                    | Function::SelectedArea
                    | Function::Table(_)
                    | Function::Session(
                        SessionFunction::Dbc
                            | SessionFunction::TxnLevel
                            | SessionFunction::OldVal
                            | SessionFunction::GetFldState
                            | SessionFunction::CursorGetProp
                    )
            ) && args.iter().all(read_only)
        }
        _ => false,
    }
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Character(_) => "Character",
        Value::Number(_) => "Numeric",
        Value::Date(_) => "Date",
        Value::DateTime(_) => "DateTime",
        Value::Binary(_) => "Varbinary",
        Value::Currency(_) => "Currency",
        Value::Array(_) => "Array",
        Value::Logical(_) => "Logical",
        Value::Null => "Null",
        _ => "Object",
    }
}

fn rendered(value: &Value) -> String {
    display_value(value).chars().take(4096).collect()
}

#[derive(Clone, Default)]
struct DebugOutput(Arc<Mutex<Vec<u8>>>);

impl DebugOutput {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("debugger output lock")).into_owned()
    }
}

impl Write for DebugOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut output = self.0.lock().expect("debugger output lock");
        if output.len() + bytes.len() > MAX_OUTPUT_BYTES {
            return Err(io::Error::other("debugger output limit exceeded"));
        }
        output.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
