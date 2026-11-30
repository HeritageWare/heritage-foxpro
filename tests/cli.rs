//! Implementation and integration checks with independently authored inputs.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct Fixture(PathBuf);
static FIXTURE_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

impl Fixture {
    fn new(label: &str, data: &[u8]) -> Self {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "heritage-foxpro-{}-{}-{sequence}",
            std::process::id(),
            timestamp.as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        let input = path.join(label);
        fs::write(&input, data).unwrap();
        Self(input)
    }

    fn invoke(&self, commands: &[&str], options: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_heritage-foxpro"))
            .args(commands)
            .arg(&self.0)
            .args(options)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(directory) = self.0.parent() {
            let _ = fs::remove_dir_all(directory);
        }
    }
}

#[test]
fn dbf_commands_preserve_physical_positions_and_input_bytes() {
    let data = synthetic_table();
    let path = Fixture::new("example.dbf", &data);
    let inspect = path.invoke(&["dbf", "inspect"], &[]);
    assert!(inspect.status.success(), "{:?}", inspect);
    assert_eq!(
        inspect.stdout,
        b"marker\t30\nrecords\t2\nrecord-width\t12\ntable-flags\t00\ncode-page-mark\t03\ncode-page\t1252\nfield\tNAME\tC\t3\t0\tfalse\nfield\tTOTAL\tY\t8\t4\tfalse\n"
    );
    let all = path.invoke(&["dbf", "rows"], &[]);
    assert!(all.status.success(), "{:?}", all);
    assert_eq!(
        all.stdout,
        b"recno\tdeleted\tNAME\tTOTAL\n1\tfalse\tVA  \tV0.0001\n2\ttrue\tV\\xe9  \tV-2.5000\n"
    );
    let visible = path.invoke(&["dbf", "rows"], &["--deleted", "on"]);
    assert!(visible.status.success(), "{:?}", visible);
    assert_eq!(
        visible.stdout,
        b"recno\tdeleted\tNAME\tTOTAL\n1\tfalse\tVA  \tV0.0001\n"
    );
    assert_eq!(fs::read(&path.0).unwrap(), data);
    assert_eq!(fs::read_dir(path.0.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn malformed_dbf_is_rejected() {
    let path = Fixture::new("malformed.dbf", &[0x30, 0, 0]);
    let output = path.invoke(&["dbf", "inspect"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.starts_with(b"heritage-foxpro: "));
}

#[test]
fn invalid_mode_is_a_usage_error() {
    let path = Fixture::new("unused.dbf", &[]);
    let output = path.invoke(&["dbf", "rows"], &["--deleted", "maybe"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn sql_html_exports_visible_rows_and_escapes_table_values() {
    let query = Fixture::new("view.qpr", b"SELECT NAME, TOTAL FROM report");
    let folder = query.0.parent().unwrap();
    let original = folder.join("RePoRt.DBF");
    let mut bytes = synthetic_table();
    const DATA: usize = 32 + 2 * 32 + 1 + 263;
    bytes[DATA + 1..DATA + 4].copy_from_slice(b"<&>");
    fs::write(&original, &bytes).unwrap();

    let output = query.invoke(
        &["sql", "query"],
        &[
            "--data-dir",
            folder.to_str().unwrap(),
            "--deleted",
            "on",
            "--format",
            "html",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let html = String::from_utf8(output.stdout).unwrap();
    assert!(html.contains("1 row · 2 columns"));
    assert!(html.contains("<td>&lt;&amp;&gt;</td>"));
    assert!(html.contains("<td class=\"number\">0.0001</td>"));
    assert!(!html.contains("-2.5000"));
    assert_eq!(fs::read(original).unwrap(), bytes);
}

#[test]
fn prg_reads_counts_from_the_cli_work_area() {
    let program = Fixture::new(
        "count.prg",
        b"LOCAL visible\n? RECCOUNT(), FCOUNT(), CPDBF()\nSET DELETED ON\nCOUNT TO visible\n? visible\nSET DELETED OFF\nCOUNT TO visible\n? visible",
    );
    let file = program.0.with_file_name("test table.dbf");
    let input = synthetic_table();
    fs::write(&file, &input).unwrap();
    let output = program.invoke(&["run"], &["--table", file.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"\r\n2 2 1252\r\n1\r\n2");
    assert_eq!(fs::read(&file).unwrap(), input);

    let missing = program.invoke(&["run"], &[]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8(missing.stderr)
            .unwrap()
            .contains("line 2")
    );
}

fn synthetic_table() -> Vec<u8> {
    const HEADER_LENGTH: u16 = 32 + 2 * 32 + 1 + 263;
    let mut data = vec![0_u8; usize::from(HEADER_LENGTH)];
    data[0] = 0x30;
    data[4..8].copy_from_slice(&2_u32.to_le_bytes());
    data[8..10].copy_from_slice(&HEADER_LENGTH.to_le_bytes());
    data[10..12].copy_from_slice(&12_u16.to_le_bytes());
    data[29] = 0x03;

    let name = &mut data[32..64];
    name[..4].copy_from_slice(b"NAME");
    name[11] = b'C';
    name[12..16].copy_from_slice(&1_u32.to_le_bytes());
    name[16] = 3;

    let total = &mut data[64..96];
    total[..5].copy_from_slice(b"TOTAL");
    total[11] = b'Y';
    total[12..16].copy_from_slice(&4_u32.to_le_bytes());
    total[16] = 8;
    total[17] = 4;
    data[96] = 0x0D;

    data.extend_from_slice(b" A  ");
    data.extend_from_slice(&1_i64.to_le_bytes());
    data.extend_from_slice(b"*\xe9  ");
    data.extend_from_slice(&(-25_000_i64).to_le_bytes());
    data
}

#[test]
fn form_render_resolves_explicit_class_properties_and_escapes_labels() {
    let (table, memo) = object_pair(&[
        [
            "form",
            "",
            "form",
            "Demo",
            "",
            "Width = 200\r\nHeight = 100\r\nCaption = \"A < B\"",
        ],
        [
            "action",
            "..\\controls.vcx",
            "commandbutton",
            "Run",
            "Demo",
            "Left = 17\r\nTop = 19\r\nCaption = \"Run & review\"",
        ],
    ]);
    let (classes, class_memos) = object_pair(&[[
        "commandbutton",
        "",
        "commandbutton",
        "action",
        "",
        "Width = 100\r\nHeight = 24",
    ]]);
    let path = Fixture::new("demo.scx", &table);
    let folder = path.0.parent().unwrap();
    fs::write(folder.join("demo.sct"), memo).unwrap();
    let class_path = folder.join("controls.vcx");
    fs::write(&class_path, classes).unwrap();
    fs::write(folder.join("controls.vct"), class_memos).unwrap();
    let missing_library = path.invoke(&["form", "render"], &[]);
    assert_eq!(missing_library.status.code(), Some(1));

    let class_path = class_path.to_str().unwrap();
    let html = path.invoke(&["form", "render"], &["--library", class_path]);
    assert!(html.status.success(), "{html:?}");
    let html = String::from_utf8(html.stdout).unwrap();
    assert!(html.contains("A &lt; B"));
    assert!(html.contains("Run &amp; review"));

    let tsv = path.invoke(
        &["form", "render"],
        &["--format", "tsv", "--library", class_path],
    );
    assert!(tsv.status.success(), "{tsv:?}");
    assert!(
        String::from_utf8(tsv.stdout)
            .unwrap()
            .contains("Run\tDemo\taction\tcommandbutton\t17\t19\t100\t24")
    );
    assert_eq!(fs::read(&path.0).unwrap(), table);
}

fn bound_form_fixture() -> (Fixture, PathBuf, Vec<u8>) {
    let (table, memo) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Demo",
            "",
            "Width = 200\r\nHeight = 120",
            "",
        ],
        [
            "combobox",
            "",
            "combobox",
            "Choices",
            "Demo",
            "Width = 100\r\nHeight = 20",
            "PROCEDURE Init\r\nTHIS.AddItem(\".F.\")\r\nTHIS.AddItem(\".T.\")\r\nTHIS.ListIndex = 1\r\nENDPROC\r\nPROCEDURE InteractiveChange\r\nTHISFORM.Flag.Value = EVAL(THIS.Value)\r\nENDPROC",
        ],
        [
            "checkbox",
            "",
            "checkbox",
            "Flag",
            "Demo",
            "Top = 24\r\nWidth = 100\r\nHeight = 20\r\nValue = .F.",
            "",
        ],
        [
            "textbox",
            "",
            "textbox",
            "Item",
            "Demo",
            "Top = 48\r\nWidth = 100\r\nHeight = 20\r\nControlSource = \"items.name\"",
            "",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Trap",
            "Demo",
            "Top = 78\nWidth = 100\nHeight = 20\nCaption = 'Trap'",
            "PROCEDURE Click\nTRY\nERROR 12\nCATCH TO issue\nIF issue.ErrorNo = 12\nTHIS.Caption = 'Caught locally'\nENDIF\nENDTRY\nENDPROC\nPROCEDURE Error\nTHIS.Caption = 'Unexpected handler'\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Broken",
            "Demo",
            "Left = 104\nTop = 78\nWidth = 90\nHeight = 20\nCaption = 'Broken'",
            "PROCEDURE Click\nERROR 12\nENDPROC\nPROCEDURE Error\nTHISFORM.Caption = 'Uncommitted caption'\nERROR 9\nENDPROC",
        ],
    ]);
    let form = Fixture::new("demo.scx", &table);
    let folder = form.0.parent().unwrap();
    fs::write(folder.join("demo.sct"), memo).unwrap();
    let data = synthetic_table();
    let file = folder.join("items.dbf");
    fs::write(&file, &data).unwrap();
    (form, file, data)
}

#[test]
fn form_run_dispatches_stored_change_and_refreshes_read_only_binding() {
    let (form, file, data) = bound_form_fixture();
    let option = format!("items={}", file.display());
    let args = [
        "--table",
        &option,
        "--init",
        "Choices",
        "--select",
        "Choices:2",
        "--move",
        "next",
    ];
    let trace = form.invoke(
        &["form", "run"],
        &[args.as_slice(), &["--format", "trace"]].concat(),
    );
    assert!(trace.status.success(), "{trace:?}");
    let text = String::from_utf8(trace.stdout).unwrap();
    assert!(text.contains("open\t1\tChoices\tcombobox\t.F.\t2\n"));
    assert!(text.contains("select:Choices:2\t1\tFlag\tcheckbox\t.T.\t0\n"));
    assert!(text.contains("next\t2\tItem\ttextbox\t\\xc3\\xa9  \t0\n"));
    let html = form.invoke(&["form", "run"], &args);
    assert!(html.status.success(), "{html:?}");
    let text = String::from_utf8(html.stdout).unwrap();
    assert!(text.contains("<option>.F.</option><option selected>.T.</option>"));
    assert!(text.contains("value=\"é  \""));
    assert_eq!(fs::read(file).unwrap(), data);
}

#[test]
fn form_server_dispatches_same_origin_actions_and_preserves_state_on_error() {
    let (form, file, data) = bound_form_fixture();
    let child = Command::new(env!("CARGO_BIN_EXE_heritage-foxpro"))
        .args(["form", "serve"])
        .arg(&form.0)
        .arg("--table")
        .arg(format!("items={}", file.display()))
        .args(["--init", "Choices"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = LocalServer(child);
    let mut url = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut url)
        .unwrap();
    let host = url
        .trim()
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix('/')
        .unwrap();
    assert!(host.starts_with("127.0.0.1:"));

    let get = || {
        http(
            host,
            &format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        )
    };
    let post = |origin, action: &str| {
        http(
            host,
            &format!(
                "POST /event HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: text/plain\r\nX-HeritageWare-Event: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{action}",
                action.len(),
            ),
        )
    };

    let initial = get();
    assert!(initial.starts_with("HTTP/1.1 200"));
    assert!(initial.contains("data-recno=\"1\""));
    let denied = post("http://example.invalid", "move:next");
    assert!(denied.starts_with("HTTP/1.1 403"));
    assert!(get().contains("data-revision=\"0\""));

    let origin = format!("http://{host}");
    let selected = post(&origin, "select:Choices:2");
    assert!(selected.starts_with("HTTP/1.1 200"));
    assert!(selected.contains("<option selected>.T.</option>"));
    assert!(selected.contains("data-vfp-value=\".T.\""));
    let invalid = post(&origin, "select:Choices:99");
    assert!(invalid.starts_with("HTTP/1.1 422"));
    assert!(get().contains("data-revision=\"1\""));
    let second = post(&origin, "move:next");
    assert!(second.starts_with("HTTP/1.1 200"));
    assert!(second.contains("data-recno=\"2\""));
    assert!(second.contains("value=\"é  \""));
    let caught = post(&origin, "click:Trap");
    assert!(caught.starts_with("HTTP/1.1 200"), "{caught}");
    assert!(caught.contains("Caught locally"));
    assert!(!caught.contains("Unexpected handler"));
    let broken = post(&origin, "click:Broken");
    assert!(broken.starts_with("HTTP/1.1 422"), "{broken}");
    assert!(broken.contains("Error failed while handling VFP error 12"));
    let after = get();
    assert!(after.contains("data-revision=\"3\""));
    assert!(!after.contains("Uncommitted caption"));
    assert_eq!(fs::read(file).unwrap(), data);
}

#[test]
fn form_error_dispatches_inherited_code_with_method_relative_arguments() {
    let (table, memo) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Window",
            "",
            "Caption = 'Original form'",
            "",
        ],
        [
            "action",
            "classes.vcx",
            "commandbutton",
            "Run",
            "Window",
            "Caption = 'Original button'\nWidth = 120\nHeight = 26",
            "PROCEDURE Click\n* Keep the physical line\nON ERROR DO missing.prg\nERROR 12\nENDPROC",
        ],
    ]);
    let (library, class_memo) = object_pair_with_methods(&[[
        "commandbutton",
        "",
        "commandbutton",
        "action",
        "",
        "",
        "PROCEDURE Error\nLPARAMETERS code, methodName, methodLine\nIF code = 12 AND methodName == 'Click' AND methodLine = 3\nTHIS.Caption = 'Handled <error>'\nTHISFORM.Caption = 'Recovered'\nENDIF\nENDPROC",
    ]]);
    let form = Fixture::new("window.scx", &table);
    let root = form.0.parent().unwrap();
    fs::write(root.join("window.sct"), &memo).unwrap();
    let vcx = root.join("classes.vcx");
    fs::write(&vcx, library).unwrap();
    fs::write(root.join("classes.vct"), class_memo).unwrap();

    let output = form.invoke(
        &["form", "run"],
        &["--library", vcx.to_str().unwrap(), "--click", "Run"],
    );
    assert!(output.status.success(), "{output:?}");
    let html = String::from_utf8(output.stdout).unwrap();
    assert!(html.contains("Handled &lt;error&gt;"), "{html}");
    assert!(html.contains("Recovered"));
    assert!(!html.contains("Wrong handler"));
    assert_eq!(fs::read(&form.0).unwrap(), table);
    assert_eq!(fs::read(root.join("window.sct")).unwrap(), memo);
}

#[test]
fn form_error_forwards_to_container_only_when_explicitly_requested() {
    let (table, memo) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Window",
            "",
            "Caption = 'Original form'",
            "PROCEDURE Init\nERROR 12\nENDPROC\nPROCEDURE Error\nPARAMETERS code, methodName, methodLine\nIF code = 12 AND methodName == 'Init' AND methodLine = 1\nTHIS.Caption = 'Initialized'\nENDIF\nIF code = 52 AND methodName == 'Click' AND methodLine = 1\nTHISFORM.Caption = 'Forwarded'\nTHIS.Caption = 'Parent handled'\nENDIF\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Forward",
            "Window",
            "Width = 110\nHeight = 24",
            "PROCEDURE Click\nGO TOP\nENDPROC\nPROCEDURE Error\nPARAMETERS number, description, lineNumber\nTHIS.Parent.Error(number, description, lineNumber)\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Unhandled",
            "Window",
            "Top = 40\nWidth = 110\nHeight = 24",
            "PROCEDURE Click\nERROR 9\nENDPROC",
        ],
    ]);
    let form = Fixture::new("window.scx", &table);
    fs::write(form.0.with_extension("sct"), memo).unwrap();

    let initial = form.invoke(&["form", "run"], &[]);
    assert!(initial.status.success(), "{initial:?}");
    assert!(String::from_utf8_lossy(&initial.stdout).contains("<title>Initialized</title>"));
    let forwarded = form.invoke(&["form", "run"], &["--click", "Forward"]);
    assert!(forwarded.status.success(), "{forwarded:?}");
    assert!(String::from_utf8_lossy(&forwarded.stdout).contains("<title>Parent handled</title>"));
    let unhandled = form.invoke(&["form", "run"], &["--click", "Unhandled"]);
    assert_eq!(unhandled.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unhandled.stderr).contains("Unhandled.Click"));
}

#[test]
fn form_click_uses_the_nearest_method_across_class_layers() {
    let (table, memo) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Window",
            "",
            "Width = 240\nHeight = 100",
            "",
        ],
        [
            "derived",
            "actions.vcx",
            "commandbutton",
            "Inherited",
            "Window",
            "",
            "",
        ],
        [
            "derived",
            "actions.vcx",
            "commandbutton",
            "Override",
            "Window",
            "",
            "PROCEDURE Click\nGO TOP\n_VFP.ActiveForm.Refresh\nENDPROC",
        ],
        [
            "textbox",
            "",
            "textbox",
            "Shown",
            "Window",
            "ControlSource = items.name",
            "",
        ],
    ]);
    let (library, class_memo) = object_pair_with_methods(&[
        [
            "commandbutton",
            "",
            "commandbutton",
            "base",
            "",
            "Width = 72\nHeight = 22",
            "PROCEDURE Click\nGO BOTTOM\n_VFP.ActiveForm.Refresh\nENDPROC",
        ],
        [
            "base",
            "actions.vcx",
            "commandbutton",
            "derived",
            "",
            "",
            "PROCEDURE Init\nENDPROC",
        ],
    ]);
    let fixture = Fixture::new("window.scx", &table);
    let directory = fixture.0.parent().unwrap();
    fs::write(directory.join("window.sct"), memo).unwrap();
    let vcx = directory.join("actions.vcx");
    fs::write(&vcx, library).unwrap();
    fs::write(directory.join("actions.vct"), class_memo).unwrap();
    let dbf = directory.join("items.dbf");
    fs::write(&dbf, synthetic_table()).unwrap();
    let output = fixture.invoke(
        &["form", "run"],
        &[
            "--library",
            vcx.to_str().unwrap(),
            "--table",
            &format!("items={}", dbf.display()),
            "--click",
            "Inherited",
            "--click",
            "Override",
            "--format",
            "trace",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let trace = String::from_utf8(output.stdout).unwrap();
    assert!(trace.contains("click:Inherited\t2\tShown\ttextbox\t\\xc3\\xa9  \t0\n"));
    assert!(trace.contains("click:Override\t1\tShown\ttextbox\tA  \t0\n"));
}

#[test]
fn ide_command_window_retains_session_state_and_rejects_cross_origin_commands() {
    let child = Command::new(env!("CARGO_BIN_EXE_heritage-foxpro"))
        .arg("ide")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = LocalServer(child);
    let mut address = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let origin = address.trim().trim_end_matches('/');
    let host = origin.strip_prefix("http://").unwrap();
    let submit = |from: &str, source: &str| {
        http(
            host,
            &format!(
                "POST /api/command HTTP/1.1\r\nHost: {host}\r\nOrigin: {from}\r\nContent-Type: text/plain\r\nX-HeritageWare-Event: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{source}",
                source.len()
            ),
        )
    };

    assert!(submit(origin, "STORE 41 TO answer").contains(r#"{"output":"","error":null}"#));
    assert!(submit("http://example.invalid", "answer = 1").starts_with("HTTP/1.1 403"));
    assert!(submit(origin, "answer =").contains(r#""error":"line 1:"#));
    let diagnostic = submit(origin, "? answer\n? 1 / 0");
    assert!(diagnostic.contains(r#""output":"\r\n41\r\n""#));
    assert!(
        diagnostic.contains(r#""line":2,"message":"division by zero","program":null,"code":1307"#)
    );
    assert!(
        diagnostic
            .contains("https://www.vfphelp.com/vfp9/html/81e97770-aec2-45c7-aaa9-357587f4c514.htm")
    );
    assert!(submit(origin, "answer =").contains(r#""code":null,"reference":null"#));
    assert!(submit(origin, "? answer + 1").contains(r#"{"output":"\r\n42","error":null}"#));
}

#[test]
fn prg_cli_preserves_nested_error_location_and_output() {
    let entry = Fixture::new("entry.prg", b"? 'started'\nDO child.prg\n? 'unreachable'");
    let directory = entry.0.parent().unwrap();
    fs::write(directory.join("child.prg"), b"* comment\n? 1 / 0").unwrap();
    // The CLI accepts a source path outside the data directory.
    let runner = Fixture::new("outside.prg", b"DO entry.prg");
    let result = runner.invoke(&["run"], &["--data-dir", directory.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(result.stdout, b"\r\nstarted\r\n");
    let diagnostic = String::from_utf8(result.stderr).unwrap();
    assert!(
        diagnostic.contains("child.prg: line 2: division by zero"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("VFP error 1307"), "{diagnostic}");
}

#[test]
fn prg_cli_catches_structured_error_from_project_member() {
    let entry = Fixture::new(
        "entry.prg",
        b"TRY\nDO child.prg\nCATCH TO trapped\n? trapped.ErrorNo, trapped.UserValue, trapped.LineNo\nFINALLY\n? 'cleaned'\nENDTRY",
    );
    let directory = entry.0.parent().unwrap();
    fs::write(directory.join("child.prg"), b"* child\nTHROW 'sample'").unwrap();
    let result = entry.invoke(&["run"], &["--data-dir", directory.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n2071 sample 2\r\ncleaned");
}

#[test]
fn prg_external_calls_share_handler_state_and_resume_in_the_faulting_file() {
    let entry = Fixture::new(
        "entry.prg",
        b"ON ERROR DO LogError WITH ERROR(), PROGRAM(), LINENO(), MESSAGE(1)\nDO child.prg\nDO install.prg\nERROR 'from entry'\nDO reset.prg\nERROR 'after reset'\nRETURN\nPROCEDURE LogError\nLPARAMETERS code, origin, physical, statement\n? code, origin, physical, statement\nENDPROC",
    );
    let directory = entry.0.parent().unwrap();
    fs::write(
        directory.join("child.prg"),
        b"* first\nERROR 'from child'\n? 'continued in child'",
    )
    .unwrap();
    fs::write(
        directory.join("install.prg"),
        b"ON ERROR DO installed\nRETURN\nPROCEDURE installed\n? 'installed in child', ERROR()\nENDPROC",
    ).unwrap();
    fs::write(directory.join("reset.prg"), b"ON ERROR").unwrap();
    let result = entry.invoke(&["run"], &["--data-dir", directory.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(
        result.stdout,
        b"\r\n1098 child.prg 2 ERROR 'from child'\r\ncontinued in child\r\ninstalled in child 1098"
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("entry.prg: line 6: after reset"));
}

#[test]
fn prg_external_handler_retries_the_child_statement_and_try_keeps_priority() {
    let entry = Fixture::new(
        "entry.prg",
        b"ON ERROR DO handle.prg WITH ERROR(), PROGRAM()\nTRY\nDO throws.prg\nCATCH TO problem\n? problem.ErrorNo\nENDTRY\nDO retry.prg\n? 'done'",
    );
    let directory = entry.0.parent().unwrap();
    fs::write(directory.join("throws.prg"), b"ERROR 12").unwrap();
    fs::write(
        directory.join("retry.prg"),
        b"counter = 0\nnumber = 1 / counter\n? number",
    )
    .unwrap();
    fs::write(
        directory.join("handle.prg"),
        b"LPARAMETERS code, origin\n? code, origin\ncounter = 1\nRETRY",
    )
    .unwrap();
    let result = entry.invoke(&["run"], &["--data-dir", directory.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n12\r\n1307 retry.prg\r\n1\r\ndone");
}

const DESIGNER_LOCK: &str = ".heritage-foxpro-designer.lock";

fn designer_project_fixture() -> Fixture {
    designer_project_with_objects(&[["form", "", "form", "Demo", "", "Caption = \"Before\""]])
}

fn designer_project_with_objects(objects: &[[&str; 6]]) -> Fixture {
    let fields = [
        ("NAME", b'M', 4),
        ("HOMEDIR", b'M', 4),
        ("TYPE", b'C', 1),
        ("MAINPROG", b'L', 1),
        ("EXCLUDE", b'L', 1),
    ];
    let header = 32 + fields.len() * 32 + 1 + 263;
    let mut pjx = vec![0; header];
    pjx[0] = 0x30;
    pjx[4..8].copy_from_slice(&2_u32.to_le_bytes());
    pjx[8..10].copy_from_slice(&(header as u16).to_le_bytes());
    pjx[10..12].copy_from_slice(&12_u16.to_le_bytes());
    pjx[28] = 2;
    let mut offset = 1_u32;
    for (index, (name, kind, width)) in fields.into_iter().enumerate() {
        let start = 32 + 32 * index;
        pjx[start..start + name.len()].copy_from_slice(name.as_bytes());
        pjx[start + 11] = kind;
        pjx[start + 12..start + 16].copy_from_slice(&offset.to_le_bytes());
        pjx[start + 16] = width;
        offset += u32::from(width);
    }
    pjx[header - 264] = 0x0D;
    pjx.extend_from_slice(b" \0\0\0\0\0\0\0\0HFF");
    pjx.push(b' ');
    pjx.extend_from_slice(&512_u32.to_le_bytes());
    pjx.extend_from_slice(b"\0\0\0\0KFF");
    let mut pjt = vec![0; 512];
    pjt[7] = 1;
    pjt.extend_from_slice(&1_u32.to_be_bytes());
    pjt.extend_from_slice(&8_u32.to_be_bytes());
    pjt.extend_from_slice(b"demo.scx");
    let next_block = pjt.len() as u32;
    pjt[..4].copy_from_slice(&next_block.to_be_bytes());

    let (scx, sct) = object_pair(objects);
    let form = Fixture::new("demo.scx", &scx);
    fs::write(form.0.with_extension("sct"), sct).unwrap();
    fs::write(form.0.with_extension("pjx"), pjx).unwrap();
    fs::write(form.0.with_extension("pjt"), pjt).unwrap();
    form
}

fn start_project_ide(root: &Path) -> (LocalServer, String) {
    let cargo_binary = Path::new(env!("CARGO_BIN_EXE_heritage-foxpro"));
    // A cross-compiled test can run beside the binary on the target host.
    let binary = if cargo_binary.is_file() {
        cargo_binary.to_owned()
    } else {
        std::env::current_exe()
            .unwrap()
            .with_file_name(cargo_binary.file_name().unwrap())
    };
    let child = Command::new(binary)
        .args(["ide", "--root"])
        .arg(root)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = LocalServer(child);
    let mut address = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    (server, address.trim().trim_end_matches('/').to_owned())
}

fn designer_request(origin: &str, action: &str, body: &str) -> String {
    let host = origin.strip_prefix("http://").unwrap();
    http(
        host,
        &format!(
            "POST /api/designer/{action} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: text/plain\r\nX-HeritageWare-Event: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    )
}

#[test]
fn project_on_error_reaches_live_form_and_respects_handler_lifetimes() {
    use heritage_foxpro::project::{Edit, edit, empty_project};

    let (scx, sct) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Window",
            "",
            "Caption = 'Before'",
            "PROCEDURE Init\nERROR 12\nTHIS.Caption = 'Initialized'\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Fallback",
            "Window",
            "Width = 110\nHeight = 22",
            "PROCEDURE Init\n? 'Member initialized'\nENDPROC\nPROCEDURE Click\n* Comment counts as the first method line.\nERROR 1307\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Object",
            "Window",
            "Top = 24\nWidth = 110\nHeight = 22",
            "PROCEDURE Click\nERROR 12\nENDPROC\nPROCEDURE Error\nTHISFORM.Caption = 'Object handler'\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Structured",
            "Window",
            "Top = 48\nWidth = 110\nHeight = 22",
            "PROCEDURE Click\nTRY\nERROR 9\nCATCH\n? 'Structured handler'\nENDTRY\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Broken",
            "Window",
            "Top = 72\nWidth = 110\nHeight = 22",
            "PROCEDURE Click\nERROR 12\nENDPROC\nPROCEDURE Error\nERROR 9\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Replace",
            "Window",
            "Top = 96\nWidth = 110\nHeight = 22",
            "PROCEDURE Click\nON ERROR ? 'Replacement <handler>', ERROR()\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Reset",
            "Window",
            "Top = 120\nWidth = 110\nHeight = 22",
            "PROCEDURE Click\nON ERROR\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Retry",
            "Window",
            "Top = 144\nWidth = 110\nHeight = 22",
            "PROCEDURE Click\nnumber = 1 / denominator\n? 'Retried', number\nENDPROC",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Close",
            "Window",
            "Top = 168\nWidth = 110\nHeight = 22",
            "PROCEDURE Click\nTHISFORM.Release\nENDPROC",
        ],
        [
            "combobox",
            "",
            "combobox",
            "Choice",
            "Window",
            "Top = 192\nWidth = 110\nHeight = 22",
            "PROCEDURE Init\nTHIS.AddItem('First')\nENDPROC\nPROCEDURE InteractiveChange\nERROR 1307\nENDPROC",
        ],
    ]);
    let fixture = Fixture::new("demo.scx", &scx);
    let root = fixture.0.parent().unwrap();
    fs::write(root.join("demo.sct"), sct).unwrap();
    fs::write(
        root.join("startup.prg"),
        "logCount = 0\ndenominator = 0\nDO handlers/install.prg\nDO FORM demo.scx\nREAD EVENTS",
    )
    .unwrap();
    fs::create_dir(root.join("handlers")).unwrap();
    fs::write(
        root.join("handlers/install.prg"),
        "ON ERROR DO LogError WITH ERROR(), PROGRAM(), LINENO(), MESSAGE(1), logCount\nRETURN\nPROCEDURE LogError\nLPARAMETERS code, origin, physical, statement, count\nDO report.prg WITH code, origin, physical, statement, count\nENDPROC",
    ).unwrap();
    fs::write(
        root.join("handlers/report.prg"),
        "LPARAMETERS code, origin, physical, statement, count\ncount = count + 1\n? 'Global', count, code, origin, physical, statement\nIF statement == 'number = 1 / denominator'\ndenominator = 1\nRETRY\nENDIF\nTHISFORM.Caption = 'Global handler'",
    ).unwrap();
    let (pjx, pjt) = empty_project("demo.pjx", "").unwrap();
    let (pjx, pjt) = edit(
        &pjx,
        &pjt,
        Edit::Add {
            name: "startup.prg",
            kind: b'P',
        },
    )
    .unwrap();
    let (pjx, pjt) = edit(
        &pjx,
        &pjt,
        Edit::Add {
            name: "demo.scx",
            kind: b'K',
        },
    )
    .unwrap();
    let (pjx, pjt) = edit(&pjx, &pjt, Edit::SetMain(0)).unwrap();
    fs::write(root.join("demo.pjx"), pjx).unwrap();
    fs::write(root.join("demo.pjt"), pjt).unwrap();
    let (_server, ide_origin) = start_project_ide(root);

    let launch = || {
        let response = post_local(&ide_origin, "/api/project/run", "0");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let url = response
            .split_once(r#""output":""#)
            .expect(&response)
            .1
            .split('"')
            .next()
            .unwrap();
        url.trim_end_matches('/').to_owned()
    };
    let form_origin = launch();
    let fetch = |origin: &str| {
        let host = origin.strip_prefix("http://").unwrap();
        http(
            host,
            &format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        )
    };
    let initial = fetch(&form_origin);
    assert!(initial.contains("<title>Initialized</title>"), "{initial}");
    assert!(initial.contains("Member initialized"));
    assert!(initial.contains("Global 1 12 Init 1 ERROR 12"));
    let action = |control: &str| post_local(&form_origin, "/event", &format!("click:{control}"));
    let caught = action("Fallback");
    assert!(caught.starts_with("HTTP/1.1 200"), "{caught}");
    assert!(caught.contains("<title>Global handler</title>"));
    assert!(caught.contains("Global 2 1307 Click 2 ERROR 1307"));
    let object = action("Object");
    assert!(object.contains("<title>Object handler</title>"));
    assert!(!object.contains("Global "));
    let structured = action("Structured");
    assert!(structured.contains("Structured handler"));
    assert!(!structured.contains("Global "));
    let broken = action("Broken");
    assert!(broken.starts_with("HTTP/1.1 422"));
    assert!(broken.contains("Error failed while handling VFP error 12"));
    assert!(action("Fallback").contains("Global 3 1307 Click 2 ERROR 1307"));
    let retried = action("Retry");
    assert!(retried.contains("Global 4 1307 Click 1 number = 1 / denominator"));
    assert!(retried.contains("Retried 1"));
    let changed = post_local(&form_origin, "/event", "select:Choice:1");
    assert!(
        changed.contains("Global 5 1307 InteractiveChange 1 ERROR 1307"),
        "{changed}"
    );
    assert!(changed.contains("<option selected>First</option>"));
    assert!(action("Replace").starts_with("HTTP/1.1 200"));
    let replacement = action("Fallback");
    assert!(replacement.contains("Replacement &lt;handler&gt; 1307"));
    assert!(!replacement.contains("Global 6 1307"));
    assert!(action("Reset").starts_with("HTTP/1.1 200"));
    let unhandled = action("Fallback");
    assert!(unhandled.starts_with("HTTP/1.1 422"));
    assert!(unhandled.contains("VFP error 1307"));

    assert!(post_local(&ide_origin, "/api/run", "0:1").starts_with("HTTP/1.1 422"));
    assert!(post_local(&ide_origin, "/api/form/close", "1").starts_with("HTTP/1.1 200"));
    let reopened = launch();
    assert!(fetch(&reopened).contains("Global 1 12 Init 1 ERROR 12"));
    let released = post_local(&reopened, "/event", "click:Close");
    assert!(released.contains("data-form-closed"));
    assert!(fetch(&launch()).contains("Global 1 12 Init 1 ERROR 12"));
    assert_eq!(fs::read(&fixture.0).unwrap(), scx);
}

#[test]
fn read_events_holds_the_prg_stack_and_shares_state_across_forms() {
    use heritage_foxpro::project::{Edit, edit, empty_project};

    let fixture = Fixture::new("startup.prg", b"counter = 0\n? 'Starting'\nDO FORM first.scx\nDO FORM second.scx\nDO wait.prg\n? 'Main resumed', counter\nREAD EVENTS\n? 'Second cycle resumed', counter");
    let root = fixture.0.parent().unwrap();
    fs::write(
        root.join("wait.prg"),
        b"LOCAL frameValue\nframeValue = 42\nREAD EVENTS\n? 'Worker resumed', frameValue",
    )
    .unwrap();
    for (name, caption, increment, finish) in [
        ("first", "First form", 1, "THISFORM.Release"),
        ("second", "Second form", 10, "CLEAR EVENTS"),
        ("third", "Third form", 100, "THISFORM.Release"),
    ] {
        let properties = format!("Caption = '{caption}'");
        let click = format!(
            "PROCEDURE Click\nREAD EVENTS\ncounter = counter + {increment}\n? counter\nTHISFORM.Caption = 'Changed {name}'\nENDPROC"
        );
        let close = format!("PROCEDURE Click\n{finish}\nENDPROC");
        let opener = if name == "second" {
            "PROCEDURE Click\nDO FORM third.scx\nENDPROC"
        } else {
            ""
        };
        let (table, memo) = object_pair_with_methods(&[
            ["form", "", "form", "Window", "", &properties, ""],
            [
                "commandbutton",
                "",
                "commandbutton",
                "Count",
                "Window",
                "Width = 110\nHeight = 22",
                &click,
            ],
            [
                "commandbutton",
                "",
                "commandbutton",
                "Finish",
                "Window",
                "Top = 28\nWidth = 110\nHeight = 22",
                &close,
            ],
            [
                "commandbutton",
                "",
                "commandbutton",
                "Open",
                "Window",
                "Top = 56\nWidth = 110\nHeight = 22",
                opener,
            ],
        ]);
        fs::write(root.join(format!("{name}.scx")), table).unwrap();
        fs::write(root.join(format!("{name}.sct")), memo).unwrap();
    }
    let (pjx, pjt) = empty_project("demo.pjx", "").unwrap();
    let (pjx, pjt) = edit(
        &pjx,
        &pjt,
        Edit::Add {
            name: "startup.prg",
            kind: b'P',
        },
    )
    .unwrap();
    let (pjx, pjt) = edit(&pjx, &pjt, Edit::SetMain(0)).unwrap();
    fs::write(root.join("demo.pjx"), pjx).unwrap();
    fs::write(root.join("demo.pjt"), pjt).unwrap();
    let (_server, ide) = start_project_ide(root);
    let response = post_local(&ide, "/api/project/run", "0");
    assert!(response.contains(r#""waiting":true"#), "{response}");
    assert!(response.contains("Starting"));
    assert!(!response.contains("resumed"));
    let forms = response
        .split_once(r#""forms":["#)
        .unwrap()
        .1
        .split(']')
        .next()
        .unwrap();
    let mut forms = forms
        .split(',')
        .map(|url| url.trim_matches('"').trim_end_matches('/'));
    let first = forms.next().unwrap();
    let second = forms.next().unwrap();
    assert!(forms.next().is_none());
    let get = |url: &str, path: &str| {
        let (host, prefix) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap_or_else(|| (url.strip_prefix("http://").unwrap(), ""));
        let prefix = if prefix.is_empty() {
            String::new()
        } else {
            format!("/{prefix}")
        };
        http(
            host,
            &format!("GET {prefix}{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        )
    };
    let action = |url: &str, action: &str| {
        let host = url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let origin = format!("http://{host}");
        post_local(
            &origin,
            &format!("{}/event", url.strip_prefix(&origin).unwrap()),
            action,
        )
    };
    assert!(get(first, "/").contains("<title>First form</title>"));
    assert!(get(second, "/").contains("<title>Second form</title>"));
    assert!(action(first, "click:Count").contains("<title>Changed first</title>"));
    assert!(get(second, "/").contains("<title>Second form</title>"));
    assert!(action(second, "click:Count").contains("\r\n11</pre>"));
    assert!(action(second, "click:Open").starts_with("HTTP/1.1 200"));
    let update = get(&ide, "/api/run/status");
    let third = format!("{}/forms/3", first);
    assert!(update.contains(&third), "{update}");
    assert!(get(&third, "/").contains("<title>Third form</title>"));
    assert!(action(first, "click:Finish").contains("data-form-closed"));
    assert!(get(&ide, "/api/run/status").contains(r#""waiting":true"#));
    let cleared = action(second, "click:Finish");
    assert!(
        cleared.contains("<title>Changed second</title>"),
        "{cleared}"
    );
    let wait_for = |condition: &dyn Fn(&str) -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let update = get(&ide, "/api/run/status");
            if condition(&update) {
                break update;
            }
            assert!(std::time::Instant::now() < deadline, "{update}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let second_cycle =
        wait_for(&|body| body.contains("Main resumed 11") && body.contains(r#""waiting":true"#));
    assert!(second_cycle.contains(second));
    assert!(second_cycle.contains(&third));
    assert!(second_cycle.contains("Worker resumed 42"));
    assert!(!second_cycle.contains("Second cycle resumed"));
    assert!(get(second, "/").contains("<title>Changed second</title>"));
    assert!(action(&third, "click:Count").contains("\r\n111</pre>"));
    assert!(post_local(&ide, "/api/run/clear-events", "1").starts_with("HTTP/1.1 200"));
    assert!(
        wait_for(&|body| body.contains(r#""kind":"text""#)).contains("Second cycle resumed 111")
    );
}

#[test]
fn form_click_and_query_share_the_command_window_cursor_and_deleted_setting() {
    use heritage_foxpro::project::{Edit, edit, empty_project};

    let startup = Fixture::new(
        "startup.prg",
        b"USE items\nSET DELETED OFF\nDO FORM demo.scx\nREAD EVENTS",
    );
    let root = startup.0.parent().unwrap();
    fs::write(root.join("items.dbf"), synthetic_table()).unwrap();
    fs::write(root.join("visible.qpr"), "SELECT name, total FROM items").unwrap();
    let (scx, sct) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Demo",
            "",
            "Width = 180\nHeight = 100",
            "",
        ],
        [
            "cursor",
            "",
            "cursor",
            "ItemsCursor",
            "DataEnvironment",
            "Alias = 'items'\nCursorSource = 'items'",
            "",
        ],
        [
            "textbox",
            "",
            "textbox",
            "Item",
            "Demo",
            "Width = 100\nHeight = 20\nControlSource = 'items.name'",
            "",
        ],
        [
            "checkbox",
            "",
            "checkbox",
            "Flag",
            "Demo",
            "Top = 25\nWidth = 100\nHeight = 20\nValue = .F.",
            "",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "NextItem",
            "Demo",
            "Top = 50\nWidth = 100\nHeight = 20\nCaption = 'Advance'",
            concat!(
                "PROCEDURE Click\nLOCAL previous\nprevious = RECNO()\nSKIP\n",
                "IF RECNO() = previous + 1 AND DELETED() AND !EOF() AND !BOF()\n",
                "    THISFORM.Caption = 'Moved to deleted row'\n",
                "    THISFORM.Flag.Value = .T.\n",
                "    THIS.Enabled = .F.\n",
                "    THISFORM.Refresh()\n",
                "ENDIF\nSET DELETED ON\nENDPROC",
            ),
        ],
    ]);
    fs::write(root.join("demo.scx"), scx).unwrap();
    fs::write(root.join("demo.sct"), sct).unwrap();
    let (mut pjx, mut pjt) = empty_project("demo.pjx", "").unwrap();
    for (name, kind) in [
        ("startup.prg", b'P'),
        ("demo.scx", b'K'),
        ("visible.qpr", b'Q'),
    ] {
        (pjx, pjt) = edit(&pjx, &pjt, Edit::Add { name, kind }).unwrap();
    }
    let (pjx, pjt) = edit(&pjx, &pjt, Edit::SetMain(0)).unwrap();
    fs::write(root.join("demo.pjx"), pjx).unwrap();
    fs::write(root.join("demo.pjt"), pjt).unwrap();
    let (_server, ide) = start_project_ide(root);
    let command = |source| post_local(&ide, "/api/command", source);
    let query = || post_local(&ide, "/api/run", "0:2");
    assert!(command("SET DELETED ON").contains(r#""error":null"#));
    let startup = post_local(&ide, "/api/project/run", "0");
    assert!(startup.contains(r#""waiting":true"#), "{startup}");
    let url = startup
        .split_once(r#""forms":[""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let boundary = url.trim_start_matches("http://").find('/').unwrap() + "http://".len();
    assert!(query().contains("-2.5000"));
    assert!(command("? RECNO(), DELETED()").contains(r#""output":"\r\n1 .F.""#));

    let changed = post_local(
        &url[..boundary],
        &format!("{}event", &url[boundary..]),
        "click:NextItem",
    );
    assert!(changed.starts_with("HTTP/1.1 200"), "{changed}");
    assert!(
        changed.contains("<title>Moved to deleted row</title>"),
        "{changed}"
    );
    assert!(changed.contains("data-vfp-value=\".T.\""));
    assert!(changed.contains("value=\"é  \""));
    let button = changed.split_once(r#"data-vfp-name="NextItem""#).unwrap().1;
    assert!(button.split_once('>').unwrap().0.contains(" disabled"));
    assert!(command("? RECNO(), DELETED(), items.name").contains("2 .T. é  "));
    let visible = query();
    assert!(visible.contains("0.0001"), "{visible}");
    assert!(!visible.contains("-2.5000"), "{visible}");

    assert!(command("GO TOP\n? RECNO(), DELETED()").contains(r#""output":"\r\n1 .F.""#));
    let host = &url["http://".len()..boundary];
    let page = http(
        host,
        &format!(
            "GET {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
            &url[boundary..]
        ),
    );
    assert!(page.contains(r#"data-recno="1""#));
    assert!(page.contains(r#"value="A  ""#));
    assert!(command("GO 2\n? RECNO(), DELETED()").contains(r#""output":"\r\n2 .T.""#));
    assert!(command("GO 0").contains(r#""code":5"#));
    assert!(command("? RECNO()").contains(r#""output":"\r\n2""#));
    assert!(post_local(&ide, "/api/run/clear-events", "1").starts_with("HTTP/1.1 200"));
}

#[test]
fn ide_serves_icons_and_preserves_vfp_project_member_types() {
    use heritage_foxpro::project::{Edit, edit, empty_project};

    let fixture = Fixture::new("local.dbf", &synthetic_table());
    let root = fixture.0.parent().unwrap();
    let (pjx, pjt) = empty_project("demo.pjx", "").unwrap();
    let (pjx, pjt) = edit(
        &pjx,
        &pjt,
        Edit::Add {
            name: "local.dbf",
            kind: b'D',
        },
    )
    .unwrap();
    fs::write(root.join("demo.pjx"), pjx).unwrap();
    fs::write(root.join("demo.pjt"), pjt).unwrap();
    let (_server, ide) = start_project_ide(root);
    for name in ["library.FLL", "program.APP", "program.exe"] {
        fs::write(root.join(name), b"synthetic asset").unwrap();
        let reply = post_local(&ide, "/api/project/edit", &format!("0\nadd\n{name}"));
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    }
    let host = ide.trim_start_matches("http://");
    let get = |route| {
        http(
            host,
            &format!("GET {route} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
        )
    };
    let listing = get("/api/project?project=0");
    for (name, kind) in [
        ("local.dbf", "Free Tables"),
        ("library.FLL", "API Libraries"),
        ("program.APP", "Applications"),
        ("program.exe", "Applications"),
    ] {
        assert!(
            listing.contains(&format!(r#""name":"{name}","kind":"{kind}""#)),
            "{listing}"
        );
    }
    let icons = get("/icons.svg");
    assert!(icons.starts_with("HTTP/1.1 200"), "{icons}");
    assert!(
        icons
            .to_ascii_lowercase()
            .contains("content-type: image/svg+xml")
    );
    assert!(icons.contains("img-src 'self';"));
    assert!(icons.contains("<svg"));
}

#[test]
fn command_work_areas_publish_live_aliases_and_field_descriptors() {
    let table = Fixture::new("customers.dbf", &synthetic_table());
    let root = table.0.parent().unwrap();
    let (_server, origin) = start_project_ide(root);
    let command = |source| post_local(&origin, "/api/command", source);
    let areas = || {
        let host = origin.strip_prefix("http://").unwrap();
        http(
            host,
            &format!(
                "GET /api/source/work-areas HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
            ),
        )
    };
    assert!(command("USE customers ALIAS clients").contains(r#""error":null"#));
    assert!(command("SKIP").contains(r#""error":null"#));
    assert!(command("? RECNO()").contains(r#""output":"\r\n2""#));
    assert!(command("USE customers IN 0 ALIAS accounts").contains(r#""error":null"#));
    assert!(command("SELECT accounts").contains(r#""error":null"#));
    assert!(command("USE missing").contains("was not found"));
    let result = areas();
    assert!(result.contains(r#""selected":true,"alias":"ACCOUNTS""#));
    assert!(result.contains(r#""selected":false,"alias":"CLIENTS""#));
    assert!(result.contains(r#"{"name":"NAME","kind":"C","width":3,"decimals":0}"#));
    assert!(result.contains(r#"{"name":"TOTAL","kind":"Y","width":8,"decimals":4}"#));
    assert!(command("USE").contains(r#""error":null"#));
    let result = areas();
    assert!(!result.contains("ACCOUNTS"));
    assert!(result.contains(r#""selected":false,"alias":"CLIENTS""#));
    assert!(command("SELECT clients").contains(r#""error":null"#));
    assert!(areas().contains(r#""selected":true,"alias":"CLIENTS""#));
    assert_eq!(fs::read(&table.0).unwrap(), synthetic_table());
}

#[test]
fn source_editor_preserves_bytes_and_rejects_stale_saves() {
    use heritage_foxpro::project::{Edit, edit, empty_project};

    let source = Fixture::new("program.prg", b"* Caf\xe9\r\n? 'before'\r\nRETURN\r");
    let root = source.0.parent().unwrap();
    let (table, memo) = empty_project("source.pjx", "").unwrap();
    let (table, memo) = edit(
        &table,
        &memo,
        Edit::Add {
            name: "program.prg",
            kind: b'P',
        },
    )
    .unwrap();
    fs::write(root.join("source.pjx"), table).unwrap();
    fs::write(root.join("source.pjt"), memo).unwrap();
    let (_server, origin) = start_project_ide(root);
    let opened = post_local(&origin, "/api/source/open", "0:0");
    assert!(opened.starts_with("HTTP/1.1 200"), "{opened}");
    assert!(
        opened.contains(r#""text":"* Café\n? 'before'\nRETURN\n""#),
        "{opened}"
    );

    let saved = post_local(
        &origin,
        "/api/source/save",
        "1\n* Café\n? 'after'\nRETURN\n",
    );
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    assert_eq!(
        fs::read(&source.0).unwrap(),
        b"* Caf\xe9\r\n? 'after'\r\nRETURN\r"
    );

    let invalid = post_local(&origin, "/api/source/save", "1\n? '🦊'");
    assert!(invalid.contains("requires Windows-1252"), "{invalid}");
    fs::write(&source.0, b"? 'external edit'\r\n").unwrap();
    let stale = post_local(&origin, "/api/source/save", "1\n? 'stale'");
    assert!(stale.starts_with("HTTP/1.1 422"), "{stale}");
    assert!(stale.contains("changed on disk"));
    assert_eq!(fs::read(&source.0).unwrap(), b"? 'external edit'\r\n");

    fs::write(&source.0, b"\xef\xbb\xbf? 1\n").unwrap();
    assert!(post_local(&origin, "/api/source/open", "0:0").starts_with("HTTP/1.1 200"));
    assert!(post_local(&origin, "/api/source/save", "2\n? 2\n").starts_with("HTTP/1.1 200"));
    assert_eq!(fs::read(&source.0).unwrap(), b"\xef\xbb\xbf? 2\n");
}

fn post_local(origin: &str, endpoint: &str, body: &str) -> String {
    let host = origin.strip_prefix("http://").unwrap();
    http(
        host,
        &format!(
            "POST {endpoint} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: text/plain\r\nX-HeritageWare-Event: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        ),
    )
}

fn form_caption(scx: &[u8], sct: &[u8]) -> String {
    heritage_foxpro::forms::indexed_objects(scx, sct, false)
        .unwrap()
        .into_iter()
        .find(|(_, object)| object.base_class.eq_ignore_ascii_case("form"))
        .unwrap()
        .1
        .properties["caption"]
        .clone()
}

#[test]
fn prg_cli_data_directory_keeps_independent_work_areas() {
    let script = Fixture::new(
        "session.prg",
        b"USE left ALIAS first\nSKIP\nUSE right IN 0 ALIAS second\n? RECNO()\nSELECT second\n? RECNO()\nUSE\nSELECT first\n? RECNO()",
    );
    let folder = script.0.parent().unwrap();
    let bytes = synthetic_table();
    fs::write(folder.join("left.dbf"), &bytes).unwrap();
    fs::write(folder.join("right.dbf"), &bytes).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", folder.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n2\r\n1\r\n2");
    assert_eq!(fs::read(folder.join("left.dbf")).unwrap(), bytes);
    assert_eq!(fs::read(folder.join("right.dbf")).unwrap(), bytes);
}

#[test]
fn prg_cli_file_directory_is_explicit_and_preserves_bytes() {
    let script = Fixture::new(
        "handles.prg",
        b"handle = FOPEN('input.bin')\ncontents = FREAD(handle, 3)\n? FCLOSE(handle)\nhandle = FCREATE('output.bin')\n? FWRITE(handle, contents), FCLOSE(handle)",
    );
    let folder = script.0.parent().unwrap();
    let input = [0x00, 0x81, 0xFF];
    fs::write(folder.join("input.bin"), input).unwrap();
    assert!(!script.invoke(&["run"], &[]).status.success());
    assert!(!folder.join("output.bin").exists());
    let result = script.invoke(&["run"], &["--file-dir", folder.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n.T.\r\n3 .T.");
    assert_eq!(fs::read(folder.join("output.bin")).unwrap(), input);
}

fn completion_assets(root: &Path) {
    let (base, base_memo) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "BaseDialog",
            "",
            "InheritedFlag = .T.",
            "PROCEDURE ResetDialog\r\n? 'synthetic-method-body'\r\nENDPROC",
        ],
        [
            "container",
            "",
            "container",
            "Details",
            "BaseDialog",
            "",
            "",
        ],
        [
            "textbox",
            "",
            "textbox",
            "CustomerText",
            "BaseDialog.Details",
            "Value = 'synthetic-private-value'",
            "",
        ],
    ]);
    fs::write(root.join("base.vcx"), base).unwrap();
    fs::write(root.join("base.vct"), base_memo).unwrap();
    let (library, library_memo) = object_pair(&[[
        "BaseDialog",
        "base.vcx",
        "form",
        "CustomerDialog",
        "",
        "DialogState = 0",
    ]]);
    fs::write(root.join("dialogs.vcx"), library).unwrap();
    fs::write(root.join("dialogs.vct"), library_memo).unwrap();
    let (completion_form, form_memo) = object_pair(&[
        [
            "CustomerDialog",
            "dialogs.vcx",
            "form",
            "CustomerForm",
            "",
            "",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "SaveButton",
            "CustomerForm",
            "",
        ],
    ]);
    fs::write(root.join("completion.scx"), completion_form).unwrap();
    fs::write(root.join("completion.sct"), form_memo).unwrap();
    let (broken, _) = object_pair(&[]);
    fs::write(root.join("broken.vcx"), broken).unwrap();
}

#[test]
fn source_completion_exposes_project_object_metadata_without_memo_contents() {
    let source = Fixture::new("program.prg", b"RETURN");
    let root = source.0.parent().unwrap();
    completion_assets(root);
    let (table, memo) = heritage_foxpro::project::empty_project("source.pjx", "").unwrap();
    fs::write(root.join("source.pjx"), table).unwrap();
    fs::write(root.join("source.pjt"), memo).unwrap();
    let (_server, origin) = start_project_ide(root);
    for path in ["program.prg", "dialogs.vcx", "completion.scx", "broken.vcx"] {
        let added = post_local(&origin, "/api/project/edit", &format!("0\nadd\n{path}"));
        assert!(added.starts_with("HTTP/1.1 200"), "{added}");
    }
    let opened = post_local(&origin, "/api/source/open", "0:0");
    assert!(opened.starts_with("HTTP/1.1 200"), "{opened}");
    assert!(opened.contains(r#""library":"base.vcx","properties":["dialogstate"]"#));
    assert!(opened.contains(r#""methods":["ResetDialog"]"#));
    assert!(opened.contains(r#""name":"CustomerText","parent":"BaseDialog.Details""#));
    assert!(opened.contains(r#""name":"SaveButton","parent":"CustomerForm""#));
    assert!(!opened.contains("synthetic-private-value"));
    assert!(!opened.contains("synthetic-method-body"));
    assert!(!opened.contains("broken.vcx"));
}

#[test]
#[ignore = "requires Node.js and a Playwright Chromium installation; see TESTING.md"]
fn ide_designer_browser_round_trip() {
    let form = designer_project_with_objects(&[
        [
            "form",
            "",
            "form",
            "Demo",
            "",
            "Caption = \"Demo\"\r\nWidth = 320\r\nHeight = 240",
        ],
        [
            "label",
            "",
            "label",
            "SummaryLabel",
            "Demo",
            "Caption = \"Before\"\r\nLeft = 32\r\nTop = 24\r\nWidth = 100\r\nHeight = 20",
        ],
    ]);
    let root = form.0.parent().unwrap();
    fs::write(root.join("customers.dbf"), synthetic_table()).unwrap();
    fs::write(root.join("launch.prg"), b"TRY\nERROR 12\nCATCH TO handled WHEN handled.ErrorNo = 12\n? 'Main'\nFINALLY\n?? ' cleaned'\nENDTRY\nERROR 1307").unwrap();
    let (events, events_memo) = object_pair_with_methods(&[
        ["form", "", "form", "Events", "", "Caption = 'Events'", ""],
        [
            "commandbutton",
            "",
            "commandbutton",
            "OpenAnother",
            "Events",
            "Width = 118\nHeight = 24\nCaption = 'Open another'",
            "PROCEDURE Click\nDO FORM demo.scx\nTHISFORM.Caption = 'Another form opened'\nENDPROC",
        ],
    ]);
    fs::write(root.join("events.scx"), events).unwrap();
    fs::write(root.join("events.sct"), events_memo).unwrap();
    fs::write(
        root.join("events.prg"),
        b"? 'Before events'\nDO FORM demo.scx\nDO FORM events.scx\nREAD EVENTS\n? 'Between cycles'\nREAD EVENTS\n? 'After events'",
    ).unwrap();
    fs::write(root.join("notes.txt"), b"Keep this file").unwrap();
    completion_assets(root);
    let (_server, origin) = start_project_ide(root);
    let status = Command::new("node")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["tests/browser/form-designer.mjs", &origin])
        .status()
        .expect("start the browser test with Node.js; see TESTING.md");
    assert!(status.success(), "browser workflow failed: {status}");

    let scx = fs::read(&form.0).unwrap();
    let sct = fs::read(form.0.with_extension("sct")).unwrap();
    let objects = heritage_foxpro::forms::indexed_objects(&scx, &sct, false).unwrap();
    let (_, label) = objects
        .iter()
        .find(|(_, object)| object.name == "SummaryLabel")
        .unwrap();
    assert_eq!(label.properties["left"], "56");
    assert_eq!(label.properties["top"], "40");
    assert_eq!(label.properties["caption"], "\"After\"");
    let root = form.0.parent().unwrap();
    assert!(!root.join("cancelled.pjx").exists() && !root.join("cancelled.pjt").exists());
    let table = fs::read(root.join("new-project.pjx")).unwrap();
    let memo = fs::read(root.join("new-project.pjt")).unwrap();
    let new_project = heritage_foxpro::project::parse(&table, &memo).unwrap();
    let entries: Vec<_> = new_project
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.main))
        .collect();
    assert_eq!(
        entries,
        [
            ("launch.prg", false),
            ("dialogs.vcx", false),
            ("completion.scx", false),
            ("broken.vcx", false),
            ("events.prg", true),
        ]
    );
    assert_eq!(fs::read(root.join("notes.txt")).unwrap(), b"Keep this file");
}

#[test]
fn ide_designer_saves_the_pair_and_rejects_competing_writers() {
    let form = designer_project_fixture();
    let memo = form.0.with_extension("sct");
    let root = form.0.parent().unwrap();
    let (_server, origin) = start_project_ide(root);
    let (_peer, peer_origin) = start_project_ide(root);
    for url in [&origin, &peer_origin] {
        let opened = designer_request(url, "open", "0:0");
        assert!(opened.starts_with("HTTP/1.1 200"), "{opened}");
        assert!(opened.contains(r#""caption":"\"Before\"""#), "{opened}");
    }

    let scx_before = fs::read(&form.0).unwrap();
    let sct_before = fs::read(&memo).unwrap();
    let lock = fs::File::create_new(root.join(DESIGNER_LOCK)).unwrap();
    lock.try_lock().unwrap();
    let save = "1\n0\tcaption\tAfter";
    let blocked = designer_request(&origin, "save", save);
    assert!(blocked.starts_with("HTTP/1.1 422"), "{blocked}");
    assert!(blocked.contains("Could not lock the form"), "{blocked}");
    assert_eq!(fs::read(&form.0).unwrap(), scx_before);
    assert_eq!(fs::read(&memo).unwrap(), sct_before);
    drop(lock);

    let saved = designer_request(&origin, "save", save);
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    assert!(saved.contains(r#""caption":"\"After\"""#), "{saved}");
    let scx_after = fs::read(&form.0).unwrap();
    let sct_after = fs::read(&memo).unwrap();
    assert_eq!(form_caption(&scx_before, &sct_after), "\"Before\"");
    assert_eq!(form_caption(&scx_after, &sct_after), "\"After\"");

    let stale = designer_request(&peer_origin, "save", "1\n0\tcaption\tStale");
    assert!(stale.starts_with("HTTP/1.1 422"), "{stale}");
    assert!(stale.contains("changed on disk"), "{stale}");
    assert_eq!(fs::read(&form.0).unwrap(), scx_after);
    assert_eq!(fs::read(&memo).unwrap(), sct_after);
    assert!(root.join(DESIGNER_LOCK).is_file());
    assert_eq!(fs::read_dir(root).unwrap().count(), 5);
}

#[cfg(windows)]
#[test]
fn ide_designer_retries_after_windows_sharing_failure() {
    use std::os::windows::fs::OpenOptionsExt;

    let form = designer_project_fixture();
    let memo = form.0.with_extension("sct");
    let root = form.0.parent().unwrap();
    let (_server, origin) = start_project_ide(root);
    let opened = designer_request(&origin, "open", "0:0");
    assert!(opened.starts_with("HTTP/1.1 200"), "{opened}");

    let scx_before = fs::read(&form.0).unwrap();
    let sct_before = fs::read(&memo).unwrap();
    // A reader who withholds FILE_SHARE_DELETE blocks replacement of the SCX.
    let reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x01 | 0x02)
        .open(&form.0)
        .unwrap();
    let save = "1\n0\tcaption\tAfter";
    let blocked = designer_request(&origin, "save", save);
    assert!(blocked.starts_with("HTTP/1.1 422"), "{blocked}");
    let memo_only = fs::read(&memo).unwrap();
    assert_ne!(memo_only, sct_before);
    assert_eq!(fs::read(&form.0).unwrap(), scx_before);
    assert_eq!(form_caption(&scx_before, &memo_only), "\"Before\"");

    drop(reader);
    let saved = designer_request(&origin, "save", save);
    assert!(saved.starts_with("HTTP/1.1 200"), "{saved}");
    assert_eq!(
        form_caption(&fs::read(&form.0).unwrap(), &fs::read(&memo).unwrap()),
        "\"After\""
    );
    assert_eq!(fs::read_dir(root).unwrap().count(), 5);
}

struct LocalServer(Child);

impl Drop for LocalServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http(host: &str, request: &str) -> String {
    let mut socket = TcpStream::connect(host).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    response
}

fn object_pair(rows: &[[&str; 6]]) -> (Vec<u8>, Vec<u8>) {
    let rows: Vec<_> = rows
        .iter()
        .map(|&[a, b, c, d, e, f]| [a, b, c, d, e, f, ""])
        .collect();
    object_pair_with_methods(&rows)
}

fn object_pair_with_methods(rows: &[[&str; 7]]) -> (Vec<u8>, Vec<u8>) {
    let columns = [
        "CLASS",
        "CLASSLOC",
        "BASECLASS",
        "OBJNAME",
        "PARENT",
        "PROPERTIES",
        "METHODS",
    ];
    let header = 32 + (columns.len() + 1) * 32 + 1 + 263;
    let width = 9 + columns.len() * 4;
    let mut table = vec![0; header];
    let mut memo = vec![0; 512];
    memo[7] = 1;
    table[0] = 0x30;
    table[28] = 2;
    table[29] = 0x57;
    table[4..8].copy_from_slice(&u32::try_from(rows.len()).unwrap().to_le_bytes());
    table[8..10].copy_from_slice(&u16::try_from(header).unwrap().to_le_bytes());
    table[10..12].copy_from_slice(&u16::try_from(width).unwrap().to_le_bytes());
    table[32..40].copy_from_slice(b"PLATFORM");
    table[43] = b'C';
    table[44..48].copy_from_slice(&1_u32.to_le_bytes());
    table[48] = 8;
    for (index, name) in columns.iter().enumerate() {
        let start = 64 + 32 * index;
        table[start..start + name.len()].copy_from_slice(name.as_bytes());
        table[start + 11] = b'M';
        table[start + 12..start + 16]
            .copy_from_slice(&u32::try_from(9 + 4 * index).unwrap().to_le_bytes());
        table[start + 16] = 4;
    }
    table[64 + columns.len() * 32] = 0x0D;
    for row in rows {
        table.extend_from_slice(b" WINDOWS ");
        for value in row {
            let pointer = if value.is_empty() {
                0
            } else {
                let pointer = u32::try_from(memo.len()).unwrap();
                memo.extend_from_slice(&1_u32.to_be_bytes());
                memo.extend_from_slice(&u32::try_from(value.len()).unwrap().to_be_bytes());
                memo.extend_from_slice(value.as_bytes());
                pointer
            };
            table.extend_from_slice(&pointer.to_le_bytes());
        }
    }
    let next_block = u32::try_from(memo.len()).unwrap();
    memo[..4].copy_from_slice(&next_block.to_be_bytes());
    (table, memo)
}

#[test]
fn prg_cli_loads_prg_and_vcx_classes_from_the_workspace() {
    let program = Fixture::new(
        "objects.prg",
        br#"
one = NEWOBJECT('Derived', 'objects.vcx', 5)
two = one
two.Entry.Caption = 'Updated'
? one.Score(), one.Entry.Caption, one == two, one.Entry.Parent == one
? ISNULL(NEWOBJECT('Cancelled', 'objects.vcx'))
three = CREATEOBJECT('FromPrg', 4)
? three.Score(), NEWOBJECT('Parent', 'library.prg', 2).Score()

DEFINE CLASS FromPrg AS Parent OF library.prg
    FUNCTION Score
        RETURN DODEFAULT() + 4
    ENDFUNC
ENDDEFINE
"#,
    );
    let root = program.0.parent().unwrap();
    fs::write(root.join("library.prg"), b"DEFINE CLASS Parent AS Custom\nTotal = 0\nPROCEDURE Init(value)\nTHIS.Total = value\nENDPROC\nFUNCTION Score\nRETURN THIS.Total\nENDFUNC\nENDDEFINE").unwrap();
    let (vcx, vct) = object_pair_with_methods(&[
        [
            "custom",
            "",
            "custom",
            "Base",
            "",
            "Total = 0",
            "PROCEDURE Init(value)\nTHIS.Total = value\nENDPROC\nFUNCTION Score\nRETURN THIS.Total\nENDFUNC",
        ],
        [
            "base",
            "objects.vcx",
            "custom",
            "Derived",
            "",
            "",
            "FUNCTION Score\nRETURN DODEFAULT() + THIS.Entry.Value\nENDFUNC",
        ],
        [
            "textbox",
            "",
            "textbox",
            "Entry",
            "Derived",
            "Value = 3\nCaption = 'Initial'",
            "",
        ],
        [
            "custom",
            "",
            "custom",
            "Cancelled",
            "",
            "",
            "PROCEDURE Init\nRETURN .F.\nENDPROC",
        ],
    ]);
    fs::write(root.join("objects.vcx"), &vcx).unwrap();
    fs::write(root.join("objects.vct"), &vct).unwrap();
    let result = program.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n8 Updated .T. .T.\r\n.T.\r\n8 2");
    assert_eq!(fs::read(root.join("objects.vcx")).unwrap(), vcx);
    assert_eq!(fs::read(root.join("objects.vct")).unwrap(), vct);
}

fn get_local(origin: &str, endpoint: &str) -> String {
    let host = origin.strip_prefix("http://").unwrap();
    http(
        host,
        &format!("GET {endpoint} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
    )
}

fn json_response(response: &str) -> &str {
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("content-type: application/json"),
        "{headers}"
    );
    body
}

#[test]
fn ide_data_session_actions_share_command_window_state() {
    let first = Fixture::new("customers.dbf", &synthetic_table());
    let folder = first.0.parent().unwrap();
    fs::create_dir(folder.join("Data")).unwrap();
    fs::write(folder.join("Data/Inventory.DBF"), synthetic_table()).unwrap();
    let (_server, origin) = start_project_ide(folder);
    let read = || get_local(&origin, "/api/data-session");
    let action = |body| post_local(&origin, "/api/data-session/action", body);
    assert_eq!(
        json_response(&read()),
        r#"{"deleted":false,"selected":null,"areas":[]}"#
    );
    let host = origin.strip_prefix("http://").unwrap();
    let forbidden = http(
        host,
        &format!(
            "POST /api/data-session/action HTTP/1.1\r\nHost: {host}\r\nContent-Type: text/plain\r\nContent-Length: 10\r\nConnection: close\r\n\r\ndeleted\non"
        ),
    );
    assert!(forbidden.starts_with("HTTP/1.1 403"), "{forbidden}");
    assert!(action("open\n../outside.dbf").starts_with("HTTP/1.1 422"));
    assert_eq!(
        json_response(&action("open\ncustomers.dbf")),
        r#"{"deleted":false,"selected":"CUSTOMERS","areas":[{"area":1,"alias":"CUSTOMERS","path":"customers.dbf","recno":1,"reccount":2,"bof":false,"eof":false,"deleted":false,"fields":2}]}"#
    );
    let opened = action("open\ndata/inventory.dbf");
    assert!(json_response(&opened).contains(r#""selected":"CUSTOMERS""#));
    assert!(
        opened.contains(r#"{"area":2,"alias":"INVENTORY","path":"Data/Inventory.DBF","recno":1"#)
    );
    let selected = action("select\ninventory");
    assert!(json_response(&selected).contains(r#""selected":"INVENTORY""#));
    let advanced = post_local(
        &origin,
        "/api/command",
        "SKIP\n? ALIAS(), RECNO(), DELETED()",
    );
    assert_eq!(
        json_response(&advanced),
        r#"{"output":"\r\nINVENTORY 2 .T.","error":null}"#
    );
    let visibility = action("deleted\non");
    assert!(json_response(&visibility).starts_with(r#"{"deleted":true,"selected":"INVENTORY""#));
    assert!(
        visibility.contains(r#""recno":2,"reccount":2,"bof":false,"eof":false,"deleted":true"#)
    );
    assert_eq!(
        json_response(&post_local(&origin, "/api/command", "SET DELETED OFF")),
        r#"{"output":"","error":null}"#
    );
    assert!(json_response(&read()).starts_with(r#"{"deleted":false"#));
    assert!(json_response(&action("deleted\noff")).starts_with(r#"{"deleted":false"#));
    let closed = action("close\nInventory");
    assert!(json_response(&closed).contains(r#""selected":null"#));
    assert!(!closed.contains("INVENTORY"), "{closed}");
    assert!(json_response(&action("select\ncustomers")).contains(r#""selected":"CUSTOMERS""#));
    assert_eq!(
        json_response(&action("close\ncustomers")),
        r#"{"deleted":false,"selected":null,"areas":[]}"#
    );
    assert_eq!(
        json_response(&post_local(
            &origin,
            "/api/command",
            "USE customers ALIAS client"
        )),
        r#"{"output":"","error":null}"#
    );
    assert!(json_response(&read()).contains(r#""alias":"CLIENT","path":"customers.dbf""#));
    let theme = get_local(&origin, "/theme-init.js");
    assert!(theme.starts_with("HTTP/1.1 200"));
    assert!(
        theme
            .to_ascii_lowercase()
            .contains("content-type: text/javascript")
    );
    assert_eq!(
        theme.split_once("\r\n\r\n").unwrap().1,
        include_str!("../ui/web/theme-init.js")
    );
}

#[test]
fn ide_designer_method_actions_round_trip_with_property_edits() {
    use heritage_foxpro::forms::{parse_with_methods, stored_methods};
    let form = designer_project_fixture();
    let root = form.0.parent().unwrap();
    let (scx, sct) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Demo",
            "",
            "Caption = 'Before'",
            "PROCEDURE Init\n? 'original'\nENDPROC\nFUNCTION Existing\nRETURN 1\nENDFUNC\n",
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Button",
            "Demo",
            "",
            "",
        ],
    ]);
    fs::write(&form.0, &scx).unwrap();
    fs::write(form.0.with_extension("sct"), &sct).unwrap();
    let (_server, origin) = start_project_ide(root);
    let opened = designer_request(&origin, "open", "0:0");
    assert!(json_response(&opened).contains(r#""methods":["Init","Existing"]"#));
    assert!(opened.contains(r#""name":"Button","class":"commandbutton","methods":[]"#));
    let original = designer_request(&origin, "method/open", "1\n0\ninit");
    assert_eq!(
        json_response(&original),
        r#"{"designer":"1","row":0,"object":"Demo","method":"init","methods":["Init","Existing"],"body":"? 'original'"}"#
    );
    let missing = designer_request(&origin, "method/open", "1\n1\nClick");
    assert!(json_response(&missing).contains(r#""body":"""#));
    let update = designer_request(
        &origin,
        "method/save",
        "1\n0\nInit\n* preserve indentation\n  ? 'café'",
    );
    assert_eq!(
        json_response(&update),
        r#"{"designer":"1","row":0,"object":"Demo","method":"Init","methods":["Init","Existing"]}"#
    );
    let after_memo = fs::read(form.0.with_extension("sct")).unwrap();
    assert_eq!(
        parse_with_methods(&scx, &after_memo).unwrap(),
        parse_with_methods(&scx, &sct).unwrap()
    );
    assert!(
        designer_request(&origin, "save", "1\n0\tcaption\tRevised").starts_with("HTTP/1.1 200")
    );
    assert!(
        designer_request(&origin, "method/save", "1\n1\nClick\nTHIS.Caption = 'Done'")
            .contains(r#""methods":["Click"]"#)
    );
    let (_peer, peer_origin) = start_project_ide(root);
    assert!(designer_request(&peer_origin, "open", "0:0").starts_with("HTTP/1.1 200"));
    let reopened = designer_request(&peer_origin, "method/open", "1\n0\nInit");
    assert!(json_response(&reopened).contains(r#""body":"* preserve indentation\r\n  ? 'café'""#));
    let removed = designer_request(&origin, "method/save", "1\n0\nInit\n \t");
    assert!(json_response(&removed).contains(r#""methods":["Existing"]"#));
    let stale = designer_request(&peer_origin, "method/save", "1\n0\nExisting\nRETURN 2");
    assert!(
        stale.starts_with("HTTP/1.1 422") && stale.contains("changed on disk"),
        "{stale}"
    );
    let updated = parse_with_methods(
        &fs::read(&form.0).unwrap(),
        &fs::read(form.0.with_extension("sct")).unwrap(),
    )
    .unwrap();
    assert_eq!(updated[0].properties["caption"], "\"Revised\"");
    assert_eq!(updated[0].methods, "FUNCTION Existing\nRETURN 1\nENDFUNC\n");
    assert_eq!(
        stored_methods(&updated[1].methods).unwrap()[0].body,
        "THIS.Caption = 'Done'"
    );
}

#[test]
fn ide_modal_form_suspends_the_prg_and_blocks_background_actions() {
    use heritage_foxpro::project::{Edit, edit, empty_project};
    let startup = Fixture::new("main.prg", b"counter = 1\n? 'Before modal'\nDO FORM cancelled.scx\nDO FORM base.scx\nDO FORM modal.scx\n? 'After modal', counter");
    let root = startup.0.parent().unwrap();
    for (name, window_type, load) in [
        ("base", 0, ""),
        ("cancelled", 1, "PROCEDURE Load\nRETURN .F.\nENDPROC"),
        (
            "modal",
            1,
            "PROCEDURE Load\n? 'Modal Load'\nENDPROC\nPROCEDURE Unload\ncounter = counter + 2\nENDPROC",
        ),
    ] {
        let properties = format!("WindowType = {window_type}");
        let (table, memo) =
            object_pair_with_methods(&[["form", "", "form", name, "", &properties, load]]);
        fs::write(root.join(format!("{name}.scx")), table).unwrap();
        fs::write(root.join(format!("{name}.sct")), memo).unwrap();
    }
    let (table, memo) = empty_project("demo.pjx", "").unwrap();
    let (table, memo) = edit(
        &table,
        &memo,
        Edit::Add {
            name: "main.prg",
            kind: b'P',
        },
    )
    .unwrap();
    let (table, memo) = edit(&table, &memo, Edit::SetMain(0)).unwrap();
    fs::write(root.join("demo.pjx"), table).unwrap();
    fs::write(root.join("demo.pjt"), memo).unwrap();
    let (_server, ide) = start_project_ide(root);
    let run = post_local(&ide, "/api/project/run", "0");
    let result = json_response(&run);
    assert!(result.contains(r#""waiting":true"#), "{result}");
    assert!(result.contains("Before modal"));
    assert!(!result.contains("After modal"));
    assert!(!result.contains("/forms/3"), "{result}");
    let forms_origin = result
        .split_once(r#""output":""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
        .trim_end_matches('/');
    let page = get_local(forms_origin, "/forms/2/");
    assert!(
        page.contains(r#"data-window-type="1" role="dialog" aria-modal="true""#),
        "{page}"
    );
    assert!(page.contains("Modal Load"));
    let refused = post_local(forms_origin, "/event", "close");
    assert!(refused.starts_with("HTTP/1.1 409"), "{refused}");
    let closed = post_local(forms_origin, "/forms/2/event", "close");
    assert!(closed.contains("data-form-closed"), "{closed}");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let status = get_local(&ide, "/api/run/status");
        if json_response(&status).contains("After modal 3") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{status}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(get_local(forms_origin, "/").contains(r#"data-window-type="0""#));
    assert!(post_local(forms_origin, "/event", "close").contains("data-form-closed"));
}

#[test]
fn prg_writes_vfp_dbf_and_memos_and_packs_only_deleted_rows() {
    let source = Fixture::new("write.prg", br#"
CREATE TABLE journal (name C(12), amount N(8,2), active L, opened D, notes M)
APPEND BLANK
REPLACE name WITH "first", amount WITH 12.34, active WITH .T., opened WITH {^2024-02-29}, notes WITH "line one"
APPEND BLANK
REPLACE name WITH "second", amount WITH 4.5, notes WITH "line two"
DELETE FOR name = "first"
SET DELETED ON
GO TOP
? ALLTRIM(name), DELETED(), RECCOUNT()
RECALL FOR name = "first"
GO TOP
? ALLTRIM(name), amount, active, opened, notes
DELETE
PACK
? RECNO(), RECCOUNT(), ALLTRIM(name), notes
USE
USE journal
? ALLTRIM(name), amount, notes
"#);
    let root = source.0.parent().unwrap();
    let result = source.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\nsecond .F. 2\r\nfirst 12.34 .T. 20240229 line one\r\n1 1 second line two\r\nsecond 4.5 line two");

    let path = root.join("journal.dbf");
    let table_bytes = fs::read(&path).unwrap();
    let memo_bytes = fs::read(path.with_extension("fpt")).unwrap();
    let table = heritage_foxpro::dbf::Table::parse(&table_bytes).unwrap();
    assert_eq!(
        (table.marker, table.table_flags, table.record_count),
        (0x30, 2, 1)
    );
    assert_eq!(&memo_bytes[6..8], &512_u16.to_be_bytes());

    fs::write(
        &source.0,
        b"USE journal\nREPLACE notes WITH 'uncommitted', amount WITH 123456789",
    )
    .unwrap();
    let failed = source.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(fs::read(&path).unwrap(), table_bytes);
    assert_eq!(fs::read(path.with_extension("fpt")).unwrap(), memo_bytes);
}

#[test]
fn prg_indexes_keep_physical_recno_and_follow_data_updates() {
    let source = Fixture::new(
        "index.prg",
        br#"
CREATE TABLE people (name C(12), priority N(8,0))
INDEX ON UPPER(name) TAG byname
APPEND BLANK
REPLACE name WITH "Zoe", priority WITH 2
APPEND BLANK
REPLACE name WITH "Amy", priority WITH 1
APPEND BLANK
REPLACE name WITH "Eve", priority WITH 3
INDEX ON priority TO ranks.idx
INDEX ON priority TAG priority
SET ORDER TO byname
GO TOP
? ALLTRIM(name), RECNO()
SKIP
? ALLTRIM(name), RECNO()
GO BOTTOM
? ALLTRIM(name), RECNO()
SEEK "amY"
? FOUND(), EOF()
SEEK "AMY"
? FOUND(), RECNO()
REPLACE name WITH "Yana" FOR priority = 1
GO TOP
? ALLTRIM(name), RECNO()
SET ORDER TO ranks.idx
SEEK 1
? FOUND(), ALLTRIM(name)
DELETE
SET DELETED ON
SEEK 1
? FOUND(), EOF()
PACK
SET ORDER TO 0
GO TOP
? ALLTRIM(name), RECNO(), RECCOUNT()
USE
USE people
SET ORDER TO byname
GO TOP
? ALLTRIM(name), RECNO()
SET ORDER TO ranks.idx
GO BOTTOM
? ALLTRIM(name), RECNO()
"#,
    );
    let root = source.0.parent().unwrap();
    let result = source.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout,
        b"\r\nAmy 2\r\nEve 3\r\nZoe 1\r\n.F. .T.\r\n.T. 2\r\nEve 3\r\n.T. Yana\r\n.F. .T.\r\nZoe 1 2\r\nEve 2\r\nEve 2"
    );
    let idx = fs::read(root.join("ranks.idx")).unwrap();
    assert_eq!(&idx[16..24], b"PRIORITY");
    assert_eq!(u16::from_le_bytes([idx[514], idx[515]]), 2);
    let cdx = fs::read(root.join("people.cdx")).unwrap();
    assert_eq!(cdx[14], 0xe0);
    let root_node = u32::from_le_bytes(cdx[..4].try_into().unwrap()) as usize;
    assert_eq!(
        u16::from_le_bytes([cdx[root_node + 2], cdx[root_node + 3]]),
        2
    );
}

#[test]
fn prg_sql_selects_a_live_cursor_and_applies_engine_behavior() {
    let source = Fixture::new(
        "query.prg",
        br#"
CREATE TABLE entries (label C(12), bucket N(3,0), amount N(8,0))
APPEND BLANK
REPLACE label WITH "first", bucket WITH 1, amount WITH 10
APPEND BLANK
REPLACE label WITH "second", bucket WITH 1, amount WITH 10
APPEND BLANK
REPLACE label WITH "third", bucket WITH 2, amount WITH 5
SELECT TOP 1 label FROM entries ORDER BY amount DESC INTO CURSOR modern
? ALIAS(), RECNO(), RECCOUNT(), ALLTRIM(label)
SET ENGINEBEHAVIOR 80
SELECT TOP 1 label FROM entries ORDER BY amount DESC INTO CURSOR legacy
SKIP
? RECNO(), RECCOUNT(), ALLTRIM(label)
SET ENGINEBEHAVIOR 70
SELECT label, SUM(amount) AS total_for_bucket FROM entries ;
 WHERE amount > 0 GROUP BY bucket HAVING SUM(amount) > 5 ORDER BY 2 DESC INTO CURSOR grouped
? ALIAS(), RECCOUNT(), ALLTRIM(label), total_for_bucket
SELECT COUNT(*) AS qty FROM entries WHERE amount > 100 INTO CURSOR empty_old
? RECCOUNT()
SET ENGINEBEHAVIOR 90
SELECT COUNT(*) AS qty, SUM(amount) AS total FROM entries WHERE amount > 100 INTO CURSOR empty_new
? RECCOUNT(), qty, total
SELECT qty FROM empty_new INTO CURSOR chained
? ALIAS(), RECNO(), qty
"#,
    );
    let root = source.0.parent().unwrap();
    let result = source.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\nMODERN 1 1 first\r\n2 2 second\r\nGROUPED 1 first 20\r\n0\r\n1 0 .NULL.\r\nCHAINED 1 0");

    for behavior in [80, 90] {
        fs::write(&source.0, format!(
            "SET ENGINEBEHAVIOR {behavior}\nSELECT label, SUM(amount) FROM entries GROUP BY bucket INTO CURSOR bad"
        )).unwrap();
        let result = source.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("GROUP BY"),
            "{result:?}"
        );
    }
}

#[test]
fn prg_preprocessor_and_dynamic_evaluation_use_live_scope() {
    let source = Fixture::new(
        "macros.prg",
        br#"
#DEFINE OUTSIDE 800
#INCLUDE "settings.h"
#IFDEF SWITCH
LOCAL result
result = MULTIPLIER * BASE
#ELSE
unsupported skipped syntax
#ENDIF
#UNDEF OUTSIDE
#IFNDEF OUTSIDE
commandText = '? EVALUATE("result + 1")'
&commandText.
#ENDIF
name = "result"
? &name + 2, &name. + 3
expression = "triple(result)"
? EVALUATE(expression)
IF &name. = 12
    ? "condition"
ENDIF
? "MULTIPLIER" && BASE
FUNCTION triple(value)
    RETURN value * 3
ENDFUNC
"#,
    );
    let root = source.0.parent().unwrap();
    fs::write(
        root.join("settings.h"),
        b"#DEFINE SWITCH\n#DEFINE BASE 4\n#DEFINE MULTIPLIER 3\n",
    )
    .unwrap();
    let result = source.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\n13\r\n14 15\r\n36\r\ncondition\r\nMULTIPLIER"
    );
    fs::write(&source.0, b"loopText = '&loopText.'\n? &loopText.").unwrap();
    let failed = source.invoke(&["run"], &[]);
    assert!(!failed.status.success(), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("macro expansion depth"));
}

#[test]
fn ide_creates_starter_files_and_edits_control_records_over_http() {
    use heritage_foxpro::{dbf, forms, project};

    let fixture = Fixture::new("marker", b"");
    let root = fixture.0.parent().unwrap();
    let (table, memo) = project::empty_project("demo.pjx", "").unwrap();
    fs::write(root.join("demo.pjx"), table).unwrap();
    fs::write(root.join("demo.pjt"), memo).unwrap();
    fs::create_dir(root.join("assets")).unwrap();
    let (_server, origin) = start_project_ide(root);
    let new = |kind, name| {
        post_local(
            &origin,
            "/api/project/new-file",
            &format!("0\n{kind}\n{name}"),
        )
    };
    for (kind, name) in [
        ('P', "assets/start.prg"),
        ('K', "fresh.scx"),
        ('D', "blank.dbf"),
        ('Q', "query.qpr"),
        ('T', "readme.txt"),
    ] {
        let response = new(kind, name);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            response.contains(&format!(r#""name":"{}""#, name.replace('/', r"\\"))),
            "{response}"
        );
    }
    let fresh = root.join("fresh.scx");
    let memo = fresh.with_extension("sct");
    assert_eq!(
        form_caption(&fs::read(&fresh).unwrap(), &fs::read(&memo).unwrap()),
        "\"Form1\""
    );
    let data = fs::read(root.join("blank.dbf")).unwrap();
    assert_eq!(dbf::Table::parse(&data).unwrap().record_count, 0);
    let project_table = fs::read(root.join("demo.pjx")).unwrap();
    let project_memo = fs::read(root.join("demo.pjt")).unwrap();
    let snapshot = project::parse(&project_table, &project_memo).unwrap();
    assert_eq!(
        snapshot
            .entries
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        b"PKDQT"
    );
    let before = fs::read(root.join("assets/start.prg")).unwrap();
    assert!(new('P', "assets/START.prg").starts_with("HTTP/1.1 422"));
    assert_eq!(fs::read(root.join("assets/start.prg")).unwrap(), before);
    assert!(new('T', "../escape.txt").starts_with("HTTP/1.1 422"));
    assert_eq!(fs::read(root.join("demo.pjx")).unwrap(), project_table);

    let open = |action: &str, body: &str| designer_request(&origin, action, body);
    let opened = open("open", "0:1");
    assert!(opened.starts_with("HTTP/1.1 200"), "{opened}");
    assert!(opened.contains(r#""name":"Form1","objects":"#), "{opened}");
    let find_row = |name: &str| {
        forms::indexed_objects(&fs::read(&fresh).unwrap(), &fs::read(&memo).unwrap(), false)
            .unwrap()
            .into_iter()
            .find(|(_, obj)| obj.name.eq_ignore_ascii_case(name))
            .map(|(row, _)| row)
            .unwrap()
    };
    let form_row = find_row("Form1");
    let label = open("control/add", "1\nlabel\n16\n20");
    assert!(label.starts_with("HTTP/1.1 200"), "{label}");
    let label1_row = find_row("Label1");
    assert!(
        label.contains(&format!(r#""selectedRow":{label1_row}"#))
            && label.contains(r#""tabIndex":1"#),
        "{label}"
    );
    let text = open("control/add", "1\ntextbox\n22\n45");
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    let text1_row = find_row("Text1");
    assert!(
        text.contains(&format!(r#""selectedRow":{text1_row}"#))
            && text.contains(r#""name":"Text1""#),
        "{text}"
    );
    let second_label = open("control/add", "1\nlabel\n20\n80");
    assert!(
        second_label.contains(r#""name":"Label2""#),
        "{second_label}"
    );
    let label2_row = find_row("Label2");
    let reordered = open(
        "tab-order",
        &format!("1\n{text1_row},{label2_row},{label1_row}"),
    );
    assert!(reordered.starts_with("HTTP/1.1 200"), "{reordered}");
    let objects =
        forms::indexed_objects(&fs::read(&fresh).unwrap(), &fs::read(&memo).unwrap(), false)
            .unwrap();
    let prop_of = |name: &str| {
        objects
            .iter()
            .find(|(_, obj)| obj.name.eq_ignore_ascii_case(name))
            .unwrap()
            .1
            .properties["tabindex"]
            .clone()
    };
    assert_eq!(prop_of("Label1"), "3");
    assert_eq!(prop_of("Text1"), "1");
    assert_eq!(prop_of("Label2"), "2");
    assert!(open("tab-order", &format!("1\n{text1_row},{text1_row}")).starts_with("HTTP/1.1 422"));
    assert!(open("control/delete", &format!("1\n{form_row}")).starts_with("HTTP/1.1 422"));
    let deleted = open("control/delete", &format!("1\n{label1_row}"));
    assert!(
        deleted.starts_with("HTTP/1.1 200") && !deleted.contains("\"Label1\""),
        "{deleted}"
    );
    let bytes = fs::read(&fresh).unwrap();
    assert!(
        dbf::Table::parse(&bytes)
            .unwrap()
            .record(label1_row)
            .unwrap()
            .deleted
    );
    let reopened = open("open", "0:1");
    assert!(
        reopened.contains(r#""name":"Label2""#) && !reopened.contains("\"Label1\""),
        "{reopened}"
    );
}

fn bundle_project(root: &Path, members: &[(&str, u8)]) -> Fixture {
    use heritage_foxpro::project::{Edit, edit, empty_project};
    let (mut table, mut memo) = empty_project("native.pjx", "").unwrap();
    for (index, &(name, kind)) in members.iter().enumerate() {
        (table, memo) = edit(&table, &memo, Edit::Add { name, kind }).unwrap();
        if kind == b'D' {
            (table, memo) = edit(
                &table,
                &memo,
                Edit::SetExcluded {
                    index,
                    excluded: false,
                },
            )
            .unwrap();
        }
    }
    (table, memo) = edit(&table, &memo, Edit::SetMain(0)).unwrap();
    let path = root.join("native.pjx");
    fs::write(&path, table).unwrap();
    fs::write(path.with_extension("pjt"), memo).unwrap();
    Fixture(path)
}

#[test]
fn bundle_runs_compiled_prg_modules_and_dbf_after_source_removal() {
    let input = Fixture::new("prepare.prg", b"CREATE TABLE inventory (label C(16), notes M)\nAPPEND BLANK\nREPLACE label WITH 'stock', notes WITH 'memo'");
    let root = input.0.parent().unwrap();
    let result = input.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    fs::write(root.join("main.prg"), b"#INCLUDE \"constants.h\"\nUSE inventory\nDO child WITH SEED\n? ALLTRIM(label), notes, RECCOUNT()").unwrap();
    fs::write(root.join("constants.h"), b"#DEFINE SEED 21").unwrap();
    fs::write(root.join("child.prg"), b"LPARAMETERS seed\n? seed * 2").unwrap();
    let project = bundle_project(
        root,
        &[
            ("main.prg", b'P'),
            ("child.prg", b'P'),
            ("inventory.dbf", b'D'),
        ],
    );
    let expected = Command::new(env!("CARGO_BIN_EXE_heritage-foxpro"))
        .arg("run")
        .arg(root.join("main.prg"))
        .arg("--data-dir")
        .arg(root)
        .output()
        .unwrap();
    assert!(expected.status.success(), "{expected:?}");
    assert_eq!(expected.stdout, b"\r\n42\r\nstock memo 1");
    run_isolated_bundle(
        project,
        &expected.stdout,
        &[
            "main.prg.hwir",
            "child.prg.hwir",
            "inventory.dbf",
            "inventory.fpt",
        ],
    );
}

#[test]
fn bundle_runs_prg_and_form_events_after_source_removal() {
    let input = Fixture::new(
        "main.prg",
        b"count = 7\n? 'before'\nDO FORM demo.scx\nREAD EVENTS\n? 'after', count",
    );
    let root = input.0.parent().unwrap();
    let (table, memo) = object_pair_with_methods(&[[
        "form",
        "",
        "form",
        "Demo",
        "",
        "Caption = \"Bundle Form\"",
        "PROCEDURE Init\ncount = count + 1\n? 'form', count\nENDPROC",
    ]]);
    fs::write(root.join("demo.scx"), table).unwrap();
    fs::write(root.join("demo.sct"), memo).unwrap();
    let expected = input.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(expected.status.success(), "{expected:?}");
    assert_eq!(expected.stdout, b"\r\nbefore\r\nform 8\r\nafter 8");
    let project = bundle_project(root, &[("main.prg", b'P'), ("demo.scx", b'K')]);
    run_isolated_bundle(
        project,
        &expected.stdout,
        &["main.prg.hwir", "demo.scx", "demo.sct"],
    );
}

fn run_isolated_bundle(project: Fixture, expected: &[u8], assets: &[&str]) {
    let clean = Fixture::new("marker", b"");
    let cwd = clean.0.parent().unwrap();
    let bundle = cwd.join("bundle with spaces");
    let first = project.invoke(&["build"], &["--output", bundle.to_str().unwrap()]);
    assert!(first.status.success(), "{first:?}");
    for asset in assets {
        assert!(bundle.join(asset).is_file(), "{asset}");
    }
    assert!(!bundle.join("main.prg").exists());
    assert!(!bundle.join("native.pjx").exists());
    fs::remove_dir_all(project.0.parent().unwrap()).unwrap();
    let binary = env!("CARGO_BIN_EXE_heritage-foxpro");
    let result = Command::new(binary)
        .arg("run-bundle")
        .arg(&bundle)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, expected);
    #[cfg(unix)]
    {
        let result = Command::new(bundle.join("run"))
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(result.stdout, expected);
    }
}

#[test]
fn prg_buffering_modes_track_changes_and_publish_or_revert_rows() {
    let source = Fixture::new(
        "buffer.prg",
        br#"
CREATE TABLE items (id I, note M)
INSERT INTO items VALUES (1, "first")
INSERT INTO items VALUES (2, "second")
? CURSORGETPROP("Buffering"), CURSORSETPROP("Buffering", 4), CURSORSETPROP("Buffering", 5)
SET MULTILOCKS ON
GO TOP
=CURSORSETPROP("Buffering", 2)
REPLACE id WITH 11
? GETFLDSTATE(-1), OLDVAL("id"), id
SKIP
? CURSORGETPROP("Buffering"), id
=CURSORSETPROP("Buffering", 3)
REPLACE id WITH 22
? TABLEREVERT(), id, GETFLDSTATE("id")
=CURSORSETPROP("Buffering", 4)
GO TOP
DELETE
RECALL
REPLACE note WITH "buffered"
? GETFLDSTATE(0), OLDVAL("note"), note
GO BOTTOM
REPLACE id WITH 23
? TABLEUPDATE(), id, GETFLDSTATE("id")
GO TOP
? TABLEREVERT(.T.), note, id
=CURSORSETPROP("Buffering", 5)
APPEND BLANK
? GETFLDSTATE(-1)
REPLACE id WITH 0, note WITH "last"
? GETFLDSTATE(-1), OLDVAL("id"), TABLEUPDATE(.T.)
USE
USE items
GO BOTTOM
? RECCOUNT(), id, note
"#,
    );
    let root = source.0.parent().unwrap();
    let output = source.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "\r\n1 .F. .F.\r\n121 1 11\r\n2 2\r\n1 2 1\r\n2 first buffered\r\n.T. 23 1\r\n1 first 11\r\n333\r\n344 .NULL. .T.\r\n3 0 last"
    );
}

#[test]
fn prg_transactions_restore_buffered_memos_and_schema_and_commit_outer_changes() {
    let fixture = Fixture::new(
        "start.prg",
        br#"
CREATE TABLE items (id I, note M)
INSERT INTO items VALUES (1, "original")
SET MULTILOCKS ON
=CURSORSETPROP("Buffering", 5)
BEGIN TRANSACTION
REPLACE note WITH "rolled back"
? TABLEUPDATE(.T.), note, TXNLEVEL()
BEGIN TRANSACTION
INSERT INTO items VALUES (2, "nested")
? TABLEUPDATE(.T.), TXNLEVEL(), RECCOUNT()
ROLLBACK
? TXNLEVEL(), RECCOUNT(), note
ROLLBACK
? TXNLEVEL(), RECCOUNT(), note
=CURSORSETPROP("Buffering", 1)
BEGIN TRANSACTION
ALTER TABLE items ADD COLUMN scratch C(8)
CREATE TABLE scratch (id I)
INSERT INTO scratch VALUES (5)
ROLLBACK
? FCOUNT(), ALIAS()
BEGIN TRANSACTION
UPDATE items SET note = "kept"
BEGIN TRANSACTION
UPDATE items SET id = 12
END TRANSACTION
? TXNLEVEL(), id, note
END TRANSACTION
? TXNLEVEL()
USE
USE items
? id, note
"#,
    );
    let root = fixture.0.parent().unwrap();
    let output = fixture.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "\r\n.T. rolled back 1\r\n.T. 2 2\r\n1 1 rolled back\r\n0 1 original\r\n2 ITEMS\r\n1 12 kept\r\n0\r\n12 kept"
    );
    assert!(!root.join("scratch.dbf").exists());
    let memo = fs::read(root.join("items.fpt")).unwrap();
    assert!(!memo.windows(11).any(|part| part == b"rolled back"));
    assert!(!memo.windows(6).any(|part| part == b"nested"));
}

#[test]
fn prg_sql_mutations_are_atomic_and_share_open_cursor_images() {
    use heritage_foxpro::dbf;

    let fixture = Fixture::new(
        "start.prg",
        br#"
CREATE TABLE items (id I, name C(8))
INSERT INTO items VALUES (1, "one")
INSERT INTO items (name, id) VALUES ("two", 2)
UPDATE items.dbf SET name = UPPER(name), id = id + 10 WHERE id = 2
? _TALLY, id, name
DELETE FROM items WHERE id = 1
? _TALLY
ALTER TABLE items ADD COLUMN memo M(4)
GO BOTTOM
UPDATE items SET memo = "memo value", name = "updated" WHERE id = 12
? FCOUNT(), id, name, memo
SET DELETED ON
SELECT id FROM items INTO CURSOR listed
? RECCOUNT(), id
"#,
    );
    let root = fixture.0.parent().unwrap();
    let options = ["--data-dir", root.to_str().unwrap()];
    let output = fixture.invoke(&["run"], &options);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "\r\n1 12 TWO     \r\n1\r\n3 12 updated  memo value\r\n1 12"
    );
    let before = fs::read(root.join("items.dbf")).unwrap();
    let before_memo = fs::read(root.join("items.fpt")).unwrap();
    fs::write(
        &fixture.0,
        br#"UPDATE items SET memo = "new", id = IIF(id = 1, 30, "bad")"#,
    )
    .unwrap();
    let output = fixture.invoke(&["run"], &options);
    assert!(!output.status.success());
    assert_eq!(fs::read(root.join("items.dbf")).unwrap(), before);
    assert_eq!(fs::read(root.join("items.fpt")).unwrap(), before_memo);
    let table = dbf::Table::parse(&before).unwrap();
    assert!(table.record(0).unwrap().deleted);
    assert!(!table.record(1).unwrap().deleted);
}

#[test]
fn prg_opens_database_metadata_and_calls_stored_procedures() {
    use heritage_foxpro::{dbc, dbf};

    let fixture = Fixture::new(
        "start.prg",
        br#"
OPEN DATABASE ("store.dbc") SHARED NOUPDATE
MODIFY DATABASE store NOWAIT NOEDIT
? NOT EMPTY(DBC()), markup(4)
USE store!stock
? ALIAS(), id
UPDATE store!stock SET id = 18 WHERE id = 17
SELECT id FROM store!stock INTO CURSOR listed
? RECCOUNT(), id
SET DATABASE TO
? EMPTY(DBC())
SET DATABASE TO store
? NOT EMPTY(DBC())
CLOSE DATABASES
? EMPTY(DBC()), USED()
"#,
    );
    let root = fixture.0.parent().unwrap();
    let (data, _) = dbf::create(&[("ID", b'I', 4, 0)]).unwrap();
    let mut editor = dbf::Editor::new(data).unwrap();
    editor.append_blank().unwrap();
    editor.set(0, "ID", &17_i32.to_le_bytes(), false).unwrap();
    fs::write(root.join("physical.dbf"), editor.finish()).unwrap();

    let (table, memo) = dbf::create(&[
        ("OBJECTID", b'I', 4, 0),
        ("PARENTID", b'I', 4, 0),
        ("OBJECTTYPE", b'C', 10, 0),
        ("OBJECTNAME", b'C', 40, 0),
        ("PROPERTY", b'M', 4, 0),
        ("CODE", b'M', 4, 0),
    ])
    .unwrap();
    let mut memo = memo.unwrap();
    let mut editor = dbf::Editor::new(table).unwrap();
    for (id, parent, kind, name) in [
        (1_i32, 0_i32, "Database", "Store"),
        (2, 1, "Table", "Stock"),
        (3, 2, "Field", "ID"),
        (4, 1, "Database", "StoredProceduresSource"),
    ] {
        let row = editor.append_blank().unwrap();
        editor
            .set(row, "OBJECTID", &id.to_le_bytes(), false)
            .unwrap();
        editor
            .set(row, "PARENTID", &parent.to_le_bytes(), false)
            .unwrap();
        editor
            .set(row, "OBJECTTYPE", kind.as_bytes(), false)
            .unwrap();
        editor
            .set(row, "OBJECTNAME", name.as_bytes(), false)
            .unwrap();
    }
    let mut properties = Vec::new();
    for (key, value) in [(1, "physical.dbf"), (9, "ID >= 0")] {
        properties.extend_from_slice(&((value.len() + 8) as u32).to_le_bytes());
        properties.extend_from_slice(&[1, 0, key]);
        properties.extend_from_slice(value.as_bytes());
        properties.push(0);
    }
    let field_rule = &properties[20..];
    for (row, bytes) in [(1, properties.as_slice()), (2, field_rule)] {
        let pointer = dbf::append_memo(&mut memo, bytes).unwrap();
        editor.set(row, "PROPERTY", &pointer, false).unwrap();
    }
    let source = b"FUNCTION markup\r\nLPARAMETERS amount\r\nRETURN amount + 3\r\nENDFUNC";
    let pointer = dbf::append_memo(&mut memo, source).unwrap();
    editor.set(3, "CODE", &pointer, false).unwrap();
    let table = editor.finish();
    let metadata = dbc::parse(&table, &memo).unwrap();
    assert_eq!(metadata.name, "Store");
    assert_eq!(metadata.tables[0].record_rule.as_deref(), Some("ID >= 0"));
    assert_eq!(metadata.tables[0].field_rules["ID"], "ID >= 0");
    assert!(dbc::parse(&table, &memo[..512]).is_err());
    fs::write(root.join("store.dbc"), table).unwrap();
    fs::write(root.join("store.dct"), memo).unwrap();
    let output = fixture.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "\r\n.T. 7\r\nSTOCK 17\r\n1 18\r\n.T.\r\n.T.\r\n.T. .T."
    );
}

#[test]
fn ide_stage_three_designers_round_trip_and_enforce_origin_and_paths() {
    use heritage_foxpro::{dbf, forms, menus, project};

    let fixture = Fixture::new("marker", b"");
    let root = fixture.0.parent().unwrap();
    let (table, memo) = project::empty_project("demo.pjx", "").unwrap();
    fs::write(root.join("demo.pjx"), table).unwrap();
    fs::write(root.join("demo.pjt"), memo).unwrap();
    let (_server, origin) = start_project_ide(root);
    let post = |route: &str, body: &str| post_local(&origin, route, body);
    for (kind, name) in [
        ('D', "items.dbf"),
        ('M', "menu.mnx"),
        ('V', "classes.vcx"),
        ('R', "report.frx"),
    ] {
        let new = post("/api/project/new-file", &format!("0\n{kind}\n{name}"));
        assert!(json_response(&new).contains(name), "{new}");
    }
    let command = post(
        "/api/command",
        "USE items\nINSERT INTO items (id) VALUES (73)",
    );
    assert!(
        json_response(&command).contains(r#""error":null"#),
        "{command}"
    );
    for body in ["0\n0", "path\nitems.dbf"] {
        let open = post("/api/table-designer/open", body);
        assert!(
            json_response(&open)
                .contains(r#"{"name":"ID","kind":"N","width":10,"decimals":0,"nullable":false}"#),
            "{open}"
        );
    }
    let table = post(
        "/api/table-designer/save",
        "items.dbf\nID|N|6|0|false\nNotes|M|4|0|true\nCost|Y|8|0|false",
    );
    assert!(
        json_response(&table)
            .contains(r#""name":"NOTES","kind":"M","width":4,"decimals":0,"nullable":true"#),
        "{table}"
    );
    let bytes = fs::read(root.join("items.dbf")).unwrap();
    let table = dbf::Table::parse(&bytes).unwrap();
    assert_eq!(
        table.record(0).unwrap().value(&table.fields[0]).unwrap(),
        dbf::Value::Bytes(b"    73")
    );
    assert!(root.join("items.fpt").is_file());
    assert!(
        json_response(&post("/api/command", "GO TOP\n? FCOUNT(), id"))
            .contains(r#""output":"\r\n3 73""#)
    );
    assert!(
        post(
            "/api/table-designer/save",
            "items.dbf\nID|N|2|0|false\nID|C|9|0|false"
        )
        .starts_with("HTTP/1.1 422")
    );
    assert_eq!(fs::read(root.join("items.dbf")).unwrap(), bytes);
    assert!(post("/api/table-designer/open", "path\n../outside.dbf").starts_with("HTTP/1.1 422"));

    let menu = post("/api/menu-designer/open", "0\n1");
    assert!(
        json_response(&menu).contains(r#""prompt":"File","resultKind":"Command","command":"QUIT""#)
    );
    let menu = post(
        "/api/menu-designer/save",
        "0\n1\nTools|Command|DO tools|CTRL+T\nSave|Procedure|? 'saved'|",
    );
    assert!(
        json_response(&menu).contains("ON SELECTION PAD HWPad1 OF _MSYSMENU DO tools"),
        "{menu}"
    );
    let generated = fs::read_to_string(root.join("menu.mpr")).unwrap();
    assert!(generated.starts_with("DEFINE MENU _MSYSMENU BAR\r\n"));
    assert!(generated.contains("PROCEDURE HWPad2Action"));
    let rows = menus::parse(
        &fs::read(root.join("menu.mnx")).unwrap(),
        &fs::read(root.join("menu.mnt")).unwrap(),
    )
    .unwrap();
    assert_eq!(rows[0].shortcut, "CTRL+T");
    assert_eq!(rows[1].result_kind, "Procedure");
    assert!(json_response(&post("/api/menu-designer/open", "0\n1")).contains("Tools"));

    let open = post("/api/class-designer/open", "0\n2");
    assert!(
        json_response(&open).contains(r#""row":1,"name":"Class1","base":"form""#),
        "{open}"
    );
    let read = post("/api/class-designer/method/open", "1\n1\nInit");
    assert!(json_response(&read).contains(r#""body":"""#), "{read}");
    let saved = post("/api/class-designer/method/save", "1\n1\nInit\nRETURN .T.");
    assert!(
        json_response(&saved).contains(r#""methods":["Init"]"#),
        "{saved}"
    );
    assert!(
        json_response(&post("/api/class-designer/method/open", "1\n1\nInit"))
            .contains("RETURN .T.")
    );
    let classes = forms::parse_with_methods(
        &fs::read(root.join("classes.vcx")).unwrap(),
        &fs::read(root.join("classes.vct")).unwrap(),
    )
    .unwrap();
    assert!(classes[0].methods.contains("RETURN .T."));
    assert!(
        post(
            "/api/class-designer/method/save",
            "999\n1\nInit\nRETURN .F."
        )
        .starts_with("HTTP/1.1 422")
    );

    let preview = post("/api/report/preview", "0\n3");
    assert!(
        json_response(&preview).contains(r#""title":"report.frx","pages":["Report"#),
        "{preview}"
    );
    assert!(preview.contains("report-page"));
    let host = origin.strip_prefix("http://").unwrap();
    let denied = http(
        host,
        &format!(
            "POST /api/report/preview HTTP/1.1\r\nHost: {host}\r\nOrigin: http://example.test\r\nContent-Type: text/plain\r\nX-HeritageWare-Event: 1\r\nContent-Length: 3\r\nConnection: close\r\n\r\n0\n3"
        ),
    );
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
}

#[test]
fn ide_debugger_steps_into_routines_keeps_live_locals_and_evaluates_watches() {
    let fixture = Fixture::new("code.prg", b"x = 42\nDO bump WITH x\n? x\nRETURN\nPROCEDURE bump\nLPARAMETERS n\nn = n + 1\n? n\nENDPROC\n");
    let root = fixture.0.parent().unwrap();
    let _project = bundle_project(root, &[("code.prg", b'P')]);
    let (_server, origin) = start_project_ide(root);
    let start = |breakpoints| {
        post_local(
            &origin,
            "/api/debugger/start",
            &format!("0\n0\n{breakpoints}"),
        )
    };
    let step = |id, action| post_local(&origin, "/api/debugger/step", &format!("{id}\n{action}"));
    let paused = start("");
    assert!(
        json_response(&paused)
            .contains(r#""sessionId":1,"file":"code.prg","line":1,"status":"paused""#),
        "{paused}"
    );
    let next = step(1, "over");
    assert!(
        json_response(&next).contains(r#""line":2,"status":"paused""#),
        "{next}"
    );
    assert!(next.contains(r#"{"name":"x","value":"42","kind":"Numeric"}"#));
    let watch = step(1, "watch-add:x + 1");
    assert!(
        json_response(&watch).contains(r#"{"expr":"x + 1","value":"43"}"#),
        "{watch}"
    );
    let inner = step(1, "into");
    let inner = json_response(&inner);
    assert!(inner.contains(r#""line":7,"status":"paused""#), "{inner}");
    assert!(inner.contains(r#""stack":[{"routine":"bump","file":"code.prg","line":7},{"routine":"main","file":"code.prg","line":2}]"#));
    assert!(json_response(&step(1, "toggle-bp:3")).contains(r#""breakpoints":[3]"#));
    assert!(json_response(&step(1, "watch-remove:x + 1")).contains(r#""watches":[]"#));
    let next = step(1, "resume");
    assert!(
        json_response(&next).contains(r#""line":3,"status":"paused""#),
        "{next}"
    );
    assert!(next.contains(r#""output":"\r\n43""#));
    let done = step(1, "resume");
    assert!(
        json_response(&done).contains(r#""status":"finished""#),
        "{done}"
    );
    assert!(done.contains(r#""output":"\r\n43\r\n43""#));
    assert!(
        json_response(&start("2"))
            .contains(r#""sessionId":2,"file":"code.prg","line":2,"status":"paused""#)
    );
    let cancelled = step(2, "cancel");
    assert!(
        json_response(&cancelled).contains(r#""status":"finished""#),
        "{cancelled}"
    );
    fs::write(&fixture.0, "? undefined_variable\n").unwrap();
    assert!(json_response(&start("99")).contains(r#""status":"error""#));
}

#[test]
fn private_form_data_session_keeps_default_work_area_and_deleted_setting() {
    use heritage_foxpro::project::{Edit, edit, empty_project};

    let (scx, sct) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "PrivateDemo",
            "",
            "DataSession = 2\nWidth = 180\nHeight = 100",
            "PROCEDURE Init\nSET DELETED ON\nSKIP\nENDPROC",
        ],
        [
            "cursor",
            "",
            "cursor",
            "ItemsCursor",
            "DataEnvironment",
            "Alias = 'items'\nCursorSource = 'items'",
            "",
        ],
        [
            "textbox",
            "",
            "textbox",
            "Item",
            "PrivateDemo",
            "Width = 100\nHeight = 20\nControlSource = 'items.name'",
            "",
        ],
    ]);
    let fixture = Fixture::new("private.scx", &scx);
    let root = fixture.0.parent().unwrap();
    fs::write(root.join("private.sct"), sct).unwrap();
    let mut items = heritage_foxpro::dbf::Editor::new(synthetic_table()).unwrap();
    let row = items.append_blank().unwrap();
    items.set(row, "NAME", b"Z", false).unwrap();
    fs::write(root.join("items.dbf"), items.finish()).unwrap();
    let (table, memo) = empty_project("demo.pjx", "").unwrap();
    let (table, memo) = edit(
        &table,
        &memo,
        Edit::Add {
            name: "private.scx",
            kind: b'K',
        },
    )
    .unwrap();
    fs::write(root.join("demo.pjx"), table).unwrap();
    fs::write(root.join("demo.pjt"), memo).unwrap();
    let (_server, origin) = start_project_ide(root);
    let command = |source| post_local(&origin, "/api/command", source);
    assert!(json_response(&command("USE items\nSET DELETED OFF")).contains(r#""error":null"#));
    let run = post_local(&origin, "/api/run", "0:0");
    let run = json_response(&run);
    let form = run
        .split_once(r#""forms":[""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let boundary = form["http://".len()..].find('/').unwrap() + "http://".len();
    let view = get_local(&form[..boundary], &form[boundary..]);
    assert!(view.contains(r#"data-recno="3""#), "{view}");
    let default_session = get_local(&origin, "/api/data-session");
    let default_session = json_response(&default_session);
    assert!(
        default_session.contains(r#""deleted":false"#),
        "{default_session}"
    );
    let position = command("? RECNO(), DELETED()");
    assert!(
        json_response(&position).contains(r#""output":"\r\n1 .F.""#),
        "{position}"
    );
}

#[test]
fn report_prg_and_cli_render_distinct_pages_and_escape_values() {
    use heritage_foxpro::dbf;

    let fixture = Fixture::new(
        "preview.prg",
        br#"
CREATE TABLE rows (id I, name C(12))
FOR n = 1 TO 8
  INSERT INTO rows VALUES (n, "<item>")
ENDFOR
USE rows
REPORT FORM list.frx TO FILE list.txt
REPORT FORM list.frx PREVIEW
"#,
    );
    let root = fixture.0.parent().unwrap();
    let (table, memo) = dbf::create(&[
        ("OBJTYPE", b'N', 2, 0),
        ("OBJCODE", b'N', 3, 0),
        ("EXPR", b'M', 4, 0),
        ("VPOS", b'N', 9, 0),
        ("HPOS", b'N', 9, 0),
        ("HEIGHT", b'N', 9, 0),
        ("WIDTH", b'N', 9, 0),
    ])
    .unwrap();
    let mut memo = memo.unwrap();
    let mut editor = dbf::Editor::new(table).unwrap();
    for (kind, code, top, left, height, expression) in [
        ("9", "1", "0", "0", "200", ""),
        ("9", "4", "200", "0", "2000", ""),
        ("9", "7", "2200", "0", "200", ""),
        ("5", "0", "0", "0", "200", "\"Inventory & stock\""),
        ("8", "0", "200", "0", "200", "id"),
        ("8", "0", "200", "400", "200", "ALLTRIM(name)"),
        ("5", "0", "2200", "0", "200", "Page footer"),
    ] {
        let row = editor.append_blank().unwrap();
        for (name, value) in [
            ("OBJTYPE", kind),
            ("OBJCODE", code),
            ("VPOS", top),
            ("HPOS", left),
            ("HEIGHT", height),
            ("WIDTH", "3000"),
        ] {
            editor.set(row, name, value.as_bytes(), true).unwrap();
        }
        let pointer = dbf::append_memo(&mut memo, expression.as_bytes()).unwrap();
        editor.set(row, "EXPR", &pointer, false).unwrap();
    }
    fs::write(root.join("list.frx"), editor.finish()).unwrap();
    fs::write(root.join("list.frt"), memo).unwrap();
    let directory = root.to_str().unwrap();
    let output = fixture.invoke(&["run"], &["--data-dir", directory]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let html = String::from_utf8(output.stdout).unwrap();
    assert_eq!(html.matches("<section").count(), 2);
    assert!(html.contains("Inventory &amp; stock"));
    assert!(html.contains("1   &lt;item&gt;"));
    let text = fs::read_to_string(root.join("list.txt")).unwrap();
    assert_eq!(text.matches("\x0c").count(), 1);
    assert_eq!(text.matches("Inventory & stock").count(), 2);
    assert_eq!(text.matches("Page footer").count(), 2);
    assert!(text.contains("8   <item>"));
    let cli = |format| {
        Command::new(env!("CARGO_BIN_EXE_heritage-foxpro"))
            .arg("report")
            .arg(root.join("list.frx"))
            .args(["--data-dir", directory, "--format", format])
            .output()
            .unwrap()
    };
    assert_eq!(cli("text").stdout, text.as_bytes());
    assert_eq!(cli("html").stdout, html.as_bytes());
}

#[test]
fn native_build_writes_macos_linux_and_windows_layouts_and_runs_portable_ir() {
    let fixture = Fixture::new("main.prg", b"? 'target'\n");
    let root = fixture.0.parent().unwrap();
    let project = bundle_project(root, &[("main.prg", b'P')]);
    for (target, layout, output_name, asset_root, launcher) in [
        (
            "macos",
            "app",
            "Target.app",
            "Contents/Resources",
            "Contents/MacOS/heritage-launcher",
        ),
        ("linux", "elf", "linux-bundle", "", "run"),
        ("windows", "windows", "windows-bundle", "", "run.cmd"),
    ] {
        let output = root.join(output_name);
        let build = project.invoke(
            &["build"],
            &["--output", output.to_str().unwrap(), "--target", target],
        );
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let manifest = fs::read_to_string(output.join(asset_root).join("heritage.bundle")).unwrap();
        assert!(manifest.contains(&format!("@target={target}\n")));
        assert!(manifest.contains(&format!("@architecture={}\n", std::env::consts::ARCH)));
        assert!(manifest.contains(&format!("@layout={layout}\n")));
        assert!(output.join(launcher).is_file());
        if target == "macos" {
            assert!(
                fs::read_to_string(output.join("Contents/Info.plist"))
                    .unwrap()
                    .contains("CFBundleExecutable")
            );
        }
        assert_eq!(
            manifest.contains("@runtime=bundled\n"),
            target == std::env::consts::OS
        );
        let run = Command::new(env!("CARGO_BIN_EXE_heritage-foxpro"))
            .arg("run-bundle")
            .arg(output)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(run.stdout, b"\r\ntarget");
    }
}

#[test]
fn buffering_conflicts_distinguish_pessimistic_reservation_and_forced_update() {
    let fixture = Fixture::new("writer.prg", b"UPDATE items SET ID = 25");
    let root = fixture.0.parent().unwrap();
    let (_server, origin) = start_project_ide(root);
    let command = |source| {
        let answer = post_local(&origin, "/api/command", source);
        json_response(&answer).to_owned()
    };
    let seed =
        command("CREATE TABLE items (id I)\nINSERT INTO items VALUES (1)\nSET MULTILOCKS ON");
    assert!(seed.contains(r#""error":null"#), "{seed}");
    let pending = command("=CURSORSETPROP('Buffering', 4)\nREPLACE id WITH 4");
    assert!(pending.contains(r#""error":null"#), "{pending}");
    let write = || fixture.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(!write().status.success());
    assert!(command("? TABLEREVERT(.T.), id").contains(r#""output":"\r\n1 1""#));
    let pending = command("=CURSORSETPROP('Buffering', 5)\nREPLACE id WITH 5");
    assert!(pending.contains(r#""error":null"#), "{pending}");
    let competing = write();
    assert!(
        competing.status.success(),
        "{}",
        String::from_utf8_lossy(&competing.stderr)
    );
    let moved = command("? TABLEUPDATE(.T.), OLDVAL('id'), id\n? TABLEUPDATE(.T., .T.), id");
    assert!(
        moved.contains(r#""output":"\r\n.F. 1 5\r\n.T. 5""#),
        "{moved}"
    );
}

#[test]
fn sql_mutation_api_operates_on_the_same_command_session() {
    use heritage_foxpro::{prg, sql};

    struct TableHost(PathBuf);
    impl prg::ProjectHost for TableHost {
        fn execute(&mut self, _: prg::ProjectCommand<'_>, _: &mut dyn Write) -> Result<(), String> {
            Err("The test host only resolves data.".into())
        }

        fn data_path(
            &mut self,
            name: &str,
            extension: &str,
            _: &str,
            _: bool,
        ) -> Result<Option<PathBuf>, String> {
            if !name.eq_ignore_ascii_case("items") || extension != "dbf" {
                return Err("Unknown test data file.".into());
            }
            Ok(Some(self.0.join("items.dbf")))
        }

        fn read_table(&mut self, name: &str) -> Result<Vec<u8>, String> {
            let path = self.data_path(name, "dbf", "", false)?.unwrap();
            fs::read(path).map_err(|err| err.to_string())
        }
    }

    let fixture = Fixture::new("marker", b"");
    let mut host = TableHost(fixture.0.parent().unwrap().canonicalize().unwrap());
    let mut session = prg::CommandSession::default();
    session
        .execute_with_host("CREATE TABLE items (id I)", &mut host, &mut Vec::new())
        .unwrap();
    let mutation = sql::Mutation::parse("INSERT INTO items VALUES (10)").unwrap();
    assert_eq!(mutation.execute(&mut session, None).unwrap(), 1);
    let mutation = sql::Mutation::parse("UPDATE items SET id = id + 3").unwrap();
    assert_eq!(mutation.execute(&mut session, None).unwrap(), 1);
    let mut output = Vec::new();
    session.execute("? id, _TALLY", &mut output).unwrap();
    assert_eq!(output, b"\r\n13 1");
    assert!(sql::Mutation::parse("DELETE FROM items\n? 3").is_err());
}

#[test]
fn transaction_commit_failure_restores_previously_published_table() {
    let fixture = Fixture::new("marker", b"");
    let folder = fixture.0.parent().unwrap();
    let (_server, origin) = start_project_ide(folder);
    let command = |source| {
        let answer = post_local(&origin, "/api/command", source);
        json_response(&answer).to_owned()
    };
    let seed = command(concat!(
        "CREATE TABLE first (id I, note M)\nINSERT INTO first VALUES (1, 'original')\n",
        "CREATE TABLE second (id I)\nINSERT INTO second VALUES (2)\n"
    ));
    assert!(seed.contains(r#""error":null"#), "{seed}");
    let first = folder.join("first.dbf");
    let memo = folder.join("first.fpt");
    let old_first = fs::read(&first).unwrap();
    let old_memo = fs::read(&memo).unwrap();
    let stage = command(concat!(
        "BEGIN TRANSACTION\n",
        "UPDATE first SET id = 10, note = 'staged'\n",
        "UPDATE second SET id = 20\n"
    ));
    assert!(stage.contains(r#""error":null"#), "{stage}");
    assert_eq!(fs::read(&first).unwrap(), old_first);
    assert_eq!(fs::read(&memo).unwrap(), old_memo);
    let second = folder.join("second.dbf");
    let mut external = fs::read(&second).unwrap();
    external[1] ^= 1;
    fs::write(&second, &external).unwrap();
    let commit = command("END TRANSACTION");
    assert!(commit.contains("table changed on disk"), "{commit}");
    assert_eq!(fs::read(&first).unwrap(), old_first);
    assert_eq!(fs::read(&memo).unwrap(), old_memo);
    assert_eq!(fs::read(&second).unwrap(), external);
    let rollback = command("? TXNLEVEL()\nROLLBACK\n? TXNLEVEL(), id");
    assert!(
        rollback.contains(r#""output":"\r\n1\r\n0 2""#),
        "{rollback}"
    );
}

#[test]
fn live_prg_standard_commands_operate_on_workspace_files_and_tables() {
    let source = br#"
        CREATE TABLE inventory (item C(10), qty N(5), notes M)
        INSERT INTO inventory (item, qty, notes) VALUES ("first", 2, "memo")
        INSERT INTO inventory (item, qty) VALUES ("second", 3)
        INSERT INTO inventory (item, qty) VALUES ("third", 5)
        sumSeen = 0
        SCAN ALL FOR qty >= 2 WHILE qty < 6
            IF qty = 3
                LOOP
            ENDIF
            sumSeen = sumSeen + qty
            IF qty = 5
                EXIT
            ENDIF
        ENDSCAN
        ? sumSeen, RECNO()
        GO TOP
        SCATTER MEMVAR MEMO
        ? m.qty, m.notes
        m.qty = 4
        GATHER MEMVAR MEMO
        SCATTER TO row MEMO
        STORE 6 TO row(2)
        GATHER FROM row MEMO
        SCATTER NAME rowObject MEMO
        WITH rowObject
            .qty = 8
        ENDWITH
        GATHER NAME rowObject MEMO
        SCATTER NAME blankRow MEMO BLANK
        ? qty, blankRow.qty, EMPTY(blankRow.notes)
        SUM qty TO sumQty
        AVERAGE qty TO avgQty
        CALCULATE MIN(qty), MAX(qty) TO ARRAY stats
        ? sumQty, ROUND(avgQty,2), stats(1), stats(2)
        ? AFIELDS(columns), columns(1,1), AUSED(areas), areas(1,1)
        COPY TO stock.csv TYPE CSV
        COPY TO stock.txt TYPE DELIMITED
        COPY TO fixed.txt TYPE SDF
        COPY TO backup
        ? FILE("stock.csv"), DIRECTORY("."), FILETOSTR("stock.csv") $ FILETOSTR("stock.csv")
        ? JUSTFNAME(FULLPATH("fixed.txt")), ADIR(files, "stock.*"), FSIZE("stock.csv") > 0
        SET SAFETY OFF
        ZAP
        ? RECCOUNT()
        APPEND FROM stock.csv TYPE CSV FOR qty > 3
        APPEND FROM stock.txt TYPE DELIMITED
        APPEND FROM fixed.txt TYPE SDF
        APPEND FROM backup FOR qty = 8
        ? RECCOUNT(), FCOUNT(), FIELD(2)
        ? STRTOFILE("abc", "file.ext"), FILETOSTR("file.ext"), LEFT(SYS(2015), 1)
    "#;
    let input = Fixture::new("standard.prg", source);
    let root = input.0.parent().unwrap();
    let result = input.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(
        output.starts_with("\r\n7 3\r\n2 memo\r\n8 0 .T.\r\n16 5.33 3 8\r\n3 ITEM 1 INVENTORY"),
        "{output:?}"
    );
    assert!(
        output.contains("\r\n.T. .T. .T.\r\nfixed.txt 2 .T.\r\n0\r\n9 3 QTY\r\n3 abc _"),
        "{output:?}"
    );
    assert_eq!(fs::read(root.join("file.ext")).unwrap(), b"abc");
}

#[test]
fn stage_four_ide_designer_routes_round_trip_and_search_project_assets() {
    let input = Fixture::new("main.prg", b"? 'Needle from PRG'\n");
    let root = input.0.parent().unwrap();
    let query = b"* Query header\nSELECT DISTINCT id, PADL(name, 8) AS label ;\n  FROM items WHERE id > 1 ORDER BY id DESC INTO CURSOR result\n";
    fs::write(root.join("select.qpr"), query).unwrap();
    for (table, memo, name, kind, object) in [
        (
            "screen.scx",
            "screen.sct",
            "Screen",
            "form",
            "Needle from SCX",
        ),
        (
            "classes.vcx",
            "classes.vct",
            "Widget",
            "custom",
            "Needle from VCX",
        ),
    ] {
        let method = format!("PROCEDURE Init\n? '{object}'\nENDPROC\n");
        let (bytes, sidecar) =
            object_pair_with_methods(&[[kind, "", kind, name, "", "Caption = 'Needle'", &method]]);
        fs::write(root.join(table), bytes).unwrap();
        fs::write(root.join(memo), sidecar).unwrap();
    }
    let (table, memo) = heritage_foxpro::reports::starter().unwrap();
    fs::write(root.join("print.frx"), table).unwrap();
    fs::write(root.join("print.frt"), memo).unwrap();
    let _project = bundle_project(
        root,
        &[
            ("main.prg", b'P'),
            ("select.qpr", b'Q'),
            ("screen.scx", b'K'),
            ("classes.vcx", b'V'),
            ("print.frx", b'R'),
        ],
    );
    let (_server, origin) = start_project_ide(root);
    let post = |route: &str, body: &str| post_local(&origin, route, body);

    let command = post(
        "/api/command",
        "PUBLIC ARRAY values[2]\nvalues(2) = 9\nSET CENTURY ON\n? STRTOFILE('test', 'note.txt')",
    );
    assert!(
        json_response(&command).contains(r#""output":"\r\n4""#),
        "{command}"
    );
    let command = post(
        "/api/command",
        "? ALEN(values), values[2], SET('CENTURY'), FILETOSTR('note.txt')",
    );
    assert!(
        json_response(&command).contains(r#""output":"\r\n2 9 ON test""#),
        "{command}"
    );

    let opened = post("/api/query-designer/open", "0\n1");
    let reply = json_response(&opened);
    for part in [
        r#""path":"select.qpr""#,
        r#""source":"* Query header\nSELECT DISTINCT"#,
        r#""tables":["items"]"#,
        r#""fields":["id","PADL(name, 8) AS label"]"#,
        r#""filter":"id > 1""#,
        r#""orderBy":"id DESC""#,
        r#""distinct":true"#,
        r#""into":"CURSOR result""#,
    ] {
        assert!(reply.contains(part), "{part}: {opened}");
    }
    let source = "SELECT * FROM stock a JOIN items b ON a.id = b.id WHERE b.name = 'Needle' INTO ARRAY results\n";
    let saved = post("/api/query-designer/save", &format!("0\n1\n{source}"));
    assert!(json_response(&saved).contains(r#""saved":true"#), "{saved}");
    assert!(
        saved.contains(r#""tables":["stock a","items b"],"fields":["*"]"#),
        "{saved}"
    );
    assert_eq!(fs::read_to_string(root.join("select.qpr")).unwrap(), source);
    assert!(post("/api/query-designer/open", "0\n0").starts_with("HTTP/1.1 422"));

    let report = post("/api/report-designer/open", "0\n4");
    assert!(
        json_response(&report).contains(r#""kind":"pageHeader","height":200"#),
        "{report}"
    );
    let updated = post(
        "/api/report-designer/save",
        "0\n4\npageHeader\tlabel\tUpdated Needle\t0\t0\t1800\t200\ndetail\tfield\t123 + 4\t0\t0\t1000\t200\nsummary\tline\t\t0\t0\t400\t200",
    );
    assert!(
        json_response(&updated).contains(r#""saved":true"#),
        "{updated}"
    );
    assert!(
        updated.contains(r#""kind":"summary","height":200"#),
        "{updated}"
    );
    assert!(updated.contains(r#""kind":"line","expr":"""#), "{updated}");
    let preview = post("/api/report/preview", "0\n4");
    let reply = json_response(&preview);
    for part in ["Updated Needle", "127", "----"] {
        assert!(reply.contains(part), "{preview}");
    }
    let invalid = post(
        "/api/report-designer/save",
        "0\n4\ndetail\tfield\t0\tNaN\t0\t1\t1",
    );
    assert!(invalid.starts_with("HTTP/1.1 422"), "{invalid}");
    assert_eq!(post("/api/report/preview", "0\n4"), preview);

    let matches = post("/api/code-references/search", "0\nneedle\n0");
    assert!(
        json_response(&matches).contains(r#""count":5"#),
        "{matches}"
    );
    for (kind, location) in [
        ("prg", "source"),
        ("qpr", "source"),
        ("scx", "Screen.Init"),
        ("vcx", "Widget.Init"),
    ] {
        assert!(
            matches.contains(&format!(
                r#""kind":"{kind}","location":"{location}","line":1"#
            )),
            "{matches}"
        );
    }
    let sensitive = post("/api/code-references/search", "0\nneedle\n1");
    assert!(
        json_response(&sensitive).contains(r#""count":0"#),
        "{sensitive}"
    );
    let classes = post("/api/class-browser/inspect", "0");
    assert!(
        json_response(&classes).contains(r#""memberId":3,"path":"classes.vcx""#),
        "{classes}"
    );
    assert!(classes.contains(r#""name":"Widget","base":"custom","parentClass":"custom","parentLibrary":"","methods":["Init"]"#), "{classes}");
    assert!(classes.contains(r#"["Caption","'Needle'"]"#), "{classes}");
}

#[test]
fn stage_5a_unquoted_includes_and_macro_handlers_run_from_a_prg() {
    let fixture = Fixture::new(
        "entry.prg",
        br#"#INCLUDE settings.h && include workspace settings
#INCLUDE 'other.h' && quoted form
#INCLUDE [inc\nested.h] && bracketed form
#IF ENABLED && conditional comment
handler = 'DO logError WITH ERROR(), MESSAGE(), LINENO(), PROGRAM()'
ON ERROR &handler && register the expanded command
? ON("ERROR") == handler, PROGRAM(1), SYS(16, 1), PROGRAM(-1)
DO fail
ON ERROR
? EMPTY(ON("ERROR")), ERROR(), MESSAGE(1), LEN(HOME()) > 2
#ELSE&& skipped branch
invalid syntax here
#ENDIF&& end conditional
RETURN
PROCEDURE fail
    ERROR MESSAGE_TEXT + SUFFIX
ENDPROC
PROCEDURE logError
    LPARAMETERS code, description, sourceLine, sourceRoutine
    ? code, description, sourceLine, sourceRoutine, PROGRAM(2)
ENDPROC
"#,
    );
    let root = fixture.0.parent().unwrap();
    fs::write(root.join("settings.h"), b"#DEFINE ENABLED 1 && enabled\n").unwrap();
    fs::write(
        root.join("other.h"),
        b"#DEFINE MESSAGE_TEXT 'synthetic && text' && retain quoted characters\n",
    )
    .unwrap();
    fs::create_dir(root.join("inc")).unwrap();
    fs::write(root.join("inc/nested.h"), b"#INCLUDE ..\\suffix.h\n").unwrap();
    fs::write(root.join("suffix.h"), b"#DEFINE SUFFIX '!'\n").unwrap();
    let result = fixture.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\n.T. entry.prg entry.prg 1\r\n1098 synthetic && text! 20 FAIL FAIL\r\n.T. 0  .T."
    );
}

#[test]
fn stage_5a_file_xml_and_session_close_commands_use_the_live_data_session() {
    let fixture = Fixture::new(
        "entry.prg",
        br#"CREATE CURSOR products (product C(12), amount I)
APPEND BLANK
REPLACE product WITH "coffee", amount WITH 3
? CURSORTOXML("products", "exchange.xml", 2, 512, 0, "1") > 0
CLOSE DATA ALL
? USED()
CLOS ALL
? USED()
? XMLTOCURSOR("exchange.xml", "reloaded", 512)
? ALIAS(), ALLTRIM(product), amount
CREATE CURSOR item (code I)
CLOSE INDE
CLOSE ALTE
CLOSE FORM
CLOSE PROC
CLEAR ALL
? USED()
"#,
    );
    let root = fixture.0.parent().unwrap();
    let result = fixture.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\n.T.\r\n.F.\r\n.F.\r\n1\r\nRELOADED coffee 3\r\n.F."
    );
    let xml = fs::read_to_string(root.join("exchange.xml")).unwrap();
    assert!(xml.contains("PRODUCT=\"coffee\""));
    assert!(!root.join("products.dbf").exists());
}

#[test]
fn stage_6a_table_functions_address_other_areas_without_reselecting() {
    let script = Fixture::new(
        "areas.prg",
        br#"
USE left ALIAS first
SKIP
USE right IN 0 ALIAS second
? RECCOUNT('SECOND'), RECNO('first'), RECNO(2), EOF('second'), DELETED(1)
? BOF(2), FCOUNT('first'), FIELD(2, 'second'), FIELD(1, 1), ALIAS(2)
? JUSTFNAME(DBF('first')), JUSTFNAME(DBF(2)), SELECT(), SELECT(0), SELECT('second')
? SELECT(1), SELECT('missing')
SELECT 32767
USE right ALIAS third
? SELECT(1), SELECT(), ALIAS(), RECCOUNT()
SELECT second
SKIP 2
? EOF('second'), EOF('first'), RECNO('second'), RECNO('first')
"#,
    );
    let root = script.0.parent().unwrap();
    let data = synthetic_table();
    fs::write(root.join("left.dbf"), &data).unwrap();
    fs::write(root.join("right.dbf"), &data).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\n2 2 1 .F. .T.\r\n.F. 2 TOTAL NAME SECOND\r\nleft.dbf right.dbf 1 1 2\r\n32767 0\r\n32766 32767 THIRD 2\r\n.T. .F. 3 2"
    );
}

#[test]
fn stage_6a_form_init_preprocesses_includes_and_runs_headless_commands() {
    let script = Fixture::new("entry.prg", b"DO FORM dialog.scx\nREAD EVENTS");
    let root = script.0.parent().unwrap();
    let (table, memo) = object_pair_with_methods(&[[
        "form",
        "",
        "form",
        "Dialog",
        "",
        "Caption = 'Dialog'",
        r#"PROCEDURE Init
#INCLUDE setup.h
#DEFINE MSG_LOC "initialized"
#IF ENABLED
DECLARE INTEGER GetTickCount IN kernel32
DEFINE WINDOW Inspector FROM 1, 1 TO 8, 25
ACTIVATE WINDOW Inspector
? MSG_LOC, TYPE("THIS"), TYPE("THIS.missing.child"), PCOUNT(), WVISIBLE("Inspector")
DEAC WIND Inspector
ACTI WIND Inspector
? WVISIBLE("Inspector")
#ELSE
unsupported skipped syntax
#ENDIF
ENDPROC"#,
    ]]);
    fs::write(root.join("dialog.scx"), table).unwrap();
    fs::write(root.join("dialog.sct"), memo).unwrap();
    fs::write(root.join("setup.h"), b"#DEFINE ENABLED 1\n").unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\ninitialized O U 0 .T.\r\n.T.");
}

#[test]
fn stage_6a_directories_legacy_ui_and_set_commands_run_in_a_scoped_prg() {
    let script = Fixture::new(
        "setup.prg",
        br#"
MD child
lcDir = "child"
CD (lcDir)
MKDIR nested
CHDIR "nested"
? JUSTFNAME(CURDIR()), JUSTFNAME(FULLPATH("test.txt"))
CD ..
RMDIR nested
CHDIR ..
RD child
? DIRECTORY("child")
ACTI SCRE
DEFI WINDOW Inspector FROM 1,1 TO 5,10
MODI WIND Inspector TITLE "Inspect"
MOVE WINDOW Inspector TO 2,2
ZOOM WINDOW Inspector MAX
SHOW WINDOW Inspector
? WEXIST("Inspector"), WVISIBLE("Inspector")
HIDE WINDOW Inspector
? WVISIBLE("Inspector")
CLEAR WINDOWS
? WEXIST("Inspector")
DEFINE MENU Example BAR
DEFINE PAD Edit OF Example PROMPT "Edit"
DEFINE POPUP Choices FROM 1,1
DEFINE BAR 1 OF Choices PROMPT "Choice"
ON SELECTION BAR 1 OF Choices ? "chosen"
ON PAD Edit OF Example ACTIVATE POPUP Choices
ACTIVATE MENU Example
ACTIVATE POPUP Choices
SHOW MENU Example
HIDE POPUP Choices
DEACTIVATE MENU Example
CLEAR POPUPS
CLEAR MENUS
SET MESSAGE TO "ready"
SET HEADINGS OFF
SET CURSOR OFF
SET LIBRARY TO example.fll
SET SYSMENU OFF
SET COLOR TO W/B
? SET("HEADINGS"), SET("CURSOR"), SET("LIBRARY"), SET("SYSMENU")
CREATE TABLE scores (rank N(4,0))
APPEND BLANK
REPLACE rank WITH 1
APPEND BLANK
REPLACE rank WITH 2
APPEND BLANK
REPLACE rank WITH 3
INDEX ON rank TAG rnk
SET ORDER TO TAG rnk ;
  DESCENDING
SET FILTER TO rank <> 2
GO TOP
? rank
SKIP
? rank
SKIP
? EOF()
SKIP -1
? rank
SCAN
    ? rank
ENDSCAN
COUNT TO visible
? visible
SET FILTER TO
SET ORDER TO rnk ASCENDING
GO TOP
? rank, EMPTY(SET("FILTER"))
"#,
    );
    let root = script.0.parent().unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\nnested test.txt\r\n.F.\r\n.T. .T.\r\n.F.\r\n.F.\r\nOFF OFF example.fll OFF\r\n3\r\n1\r\n.T.\r\n1\r\n3\r\n1\r\n2\r\n1 .T."
    );
    assert!(!root.join("child").exists());

    fs::write(&script.0, b"CD ..").unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("outside the scoped workspace"));
}

#[test]
fn stage_7a_prg_reopens_shared_tables_and_selects_into_arrays() {
    let script = Fixture::new(
        "reopen.prg",
        br#"
CREATE TABLE scores (rank I, label V(12), f F, b B, g G, q Q(4), w W, stamp T)
INSERT INTO scores (rank, label) VALUES (1, "first")
INSERT INTO scores (rank, label) VALUES (2, "second")
INDEX ON rank TAG byrank
USE ( "scores" ) SHARED ORDER TAG byrank OF scores.cdx DESCENDING AGAIN ALIAS duplicate IN 0 NOUPDATE
USE scores IN 0 AGAIN ORDER 0 SHARED
? SELECT("duplicate"), NOT EMPTY(ALIAS(3)), FCOUNT("duplicate"), JUSTFNAME(_VFP.FullName)
SELECT duplicate
GO TOP
? SET("ORDER"), rank, ALIAS()
LOCAL ARRAY results
SELECT rank, label FROM duplicate ORDER BY rank INTO ARRAY results
SYS(2333, 0)
AFIELDS(@schema)
? _TALLY, ALEN(results, 2), ALLTRIM(results(1,2)), schema(5,2), schema(8,2)
"#,
    );
    let root = script.0.parent().unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!(
            "\r\n2 .T. 8 heritage-foxpro{}\r\nBYRANK 2 DUPLICATE\r\n2 2 first M T",
            std::env::consts::EXE_SUFFIX
        )
    );
}

#[test]
fn stage_7a_form_init_runs_with_a_formset_receiver_and_inherited_defaults() {
    let script = Fixture::new("entry.prg", b"DO FORM dialog.scx\nREAD EVENTS");
    let root = script.0.parent().unwrap();
    let (table, memo) = object_pair_with_methods(&[[
        "form",
        "",
        "form",
        "Dialog",
        "",
        "Caption = 'Dialog'\nPayload = .NULL.",
        r#"PROCEDURE Init
LOCAL ARRAY payload
THISFORMSET.Payload = m.payload
THISFORMSET.Caption = "Updated"
? DODEFAULT(), Form::Activate(), THISFORMSET.Caption, ALEN(THISFORMSET.Payload), GETCOLOR(16)
ENDPROC"#,
    ]]);
    fs::write(root.join("dialog.scx"), table).unwrap();
    fs::write(root.join("dialog.sct"), memo).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n.T. .T. Updated 1 16");
}

#[test]
fn form_methods_use_windows_paths_and_resolve_formset_memory_references() {
    let script = Fixture::new(
        "entry.prg",
        br#"DO FORM Forms/dialog.scx
READ EVENTS"#,
    );
    let root = script.0.parent().unwrap();
    fs::create_dir(root.join("Forms")).unwrap();
    fs::write(root.join("Forms/marker.txt"), "scoped").unwrap();
    let (table, memo) = object_pair_with_methods(&[
        [
            "formset",
            "",
            "formset",
            "DialogSet",
            "",
            "nFormX = 12",
            r#"PROCEDURE Load
                cProcedure = SYS(16)
                nStart = AT(":", cProcedure) - 1
                nLength = RAT("\", cProcedure) - nStart
                SET DEFAULT TO (SUBSTR(cProcedure, nStart, nLength))
                ? cProcedure, SYS(16, 1) == cProcedure, FILETOSTR("marker.txt")
                SET DEFAULT TO ("z:/Forms")
                ? FILE("marker.txt")
            ENDPROC"#,
        ],
        [
            "form",
            "",
            "form",
            "Dialog",
            "DialogSet",
            "Caption = 'Dialog'",
            r#"PROCEDURE Init
                m.THISFORMSET.nFormX = m.THISFORMSET.nFormX + 1
                ? m.THIS.Name, m.THISFORM.Name, m.THISFORMSET.nFormX
                ? _SCREEN.BackColor, _SCREEN.ScaleMode
                _SCREEN.BackColor = RGB(1, 2, 3)
                _SCREEN.ScaleMode = 0
                ? _SCREEN.BackColor, _SCREEN.ScaleMode
                cPoint = ","
                SET POINT TO cPoint
                ? SET("POINT"), 2.5
                SET POINT TO "."
                ? SET("POINT")
                SET POINT TO cPoint
                SET POINT TO
                ? SET("POINT")
                WAIT WINDOW "ready" NOWAIT NOCLEAR
                WAIT WINDOW "continued" NOCLEAR
                CREATE CURSOR scratch (quantity I)
                INSERT INTO scratch VALUES (2)
                REPLACE quantity WITH 3
                ? scratch.quantity
            ENDPROC"#,
        ],
    ]);
    fs::write(root.join("Forms/dialog.scx"), table).unwrap();
    fs::write(root.join("Forms/dialog.sct"), memo).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "\r\nPROCEDURE LOAD C:\\Forms\\dialog.scx .T. scoped\r\n.T.\r\nDialog Dialog 13\r\n16777215 3\r\n197121 0\r\n, 2,5\r\n.\r\n.\r\nready\r\ncontinued\r\n3"
    );

    fs::write(
        &script.0,
        br#"SET DEFAULT TO ("C:\..")
? FILETOSTR("marker.txt")"#,
    )
    .unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(!result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("path leaves the VFP workspace"));
}

#[test]
fn form_addobject_attaches_toolbar_from_a_procedure_library() {
    let script = Fixture::new("entry.prg", b"DO FORM dialog.scx\nREAD EVENTS");
    let root = script.0.parent().unwrap();
    fs::write(
        root.join("toolbar.prg"),
        br#"
        DEFINE CLASS SampleToolbar AS ToolBar
            ADD OBJECT Divider AS SEPARATOR WITH Tag = "divider"
            ADD OBJECT Title AS LABEL WITH Caption = "Actions"
            ADD OBJECT RunButton AS CommandButton WITH Caption = "Run"
            PROCEDURE Init
                IF VARTYPE(THIS.Parent) = "O"
                    THIS.Title.Caption = THIS.Parent.Caption
                ENDIF
            ENDPROC
        ENDDEFINE
        "#,
    )
    .unwrap();
    let (table, memo) = object_pair_with_methods(&[[
        "form",
        "",
        "form",
        "Dialog",
        "",
        "Caption = 'Dialog'",
        r#"PROCEDURE Init
            SET PROCEDURE TO toolbar ADDITIVE
            oStandalone = CREATEOBJECT("SampleToolbar")
            ? oStandalone.Divider.BaseClass, oStandalone.Title.Caption
            THIS.AddObject("Actions", "SampleToolbar")
            THIS.Actions.RunButton.Caption = "Draw"
            ? THIS.Actions.Name, THIS.Actions.BaseClass, THIS.Actions.Divider.Tag
            ? THIS.Actions.Title.Caption, THIS.Actions.RunButton.Caption
        ENDPROC"#,
    ]]);
    fs::write(root.join("dialog.scx"), table).unwrap();
    fs::write(root.join("dialog.sct"), memo).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\nSEPARATOR Actions\r\nACTIONS TOOLBAR divider\r\nDialog Draw"
    );
}

#[test]
fn stage_8a_prg_runs_headless_database_table_and_dll_commands() {
    use heritage_foxpro::dbf;

    let script = Fixture::new(
        "entry.prg",
        br#"
OPEN DATA HOME() + "SAMPLES\DATA\TESTDATA" VALIDATE SHARED NOUPDATE
? JUSTFNAME(DBC())
CLOSE DATABASES
OPEN DATABASE HOME() + "Data\testdata.dbc" EXCLUSIVE
? JUSTFNAME(DBC())
CREATE TABLE items (id I, payload G)
INSERT INTO items (id) VALUES (3)
APPEND GENERAL payload FROM missing/image.bmp CLASS "Paint.Picture" DATA "data" LINK
INDEX ON id TAG byid
slot = 2
USE ("items") NODATA ORDER TAG byid OF items.cdx DESCENDING IN m.slot ALIAS spare AGAIN NOUPDATE SHARED
USE items ALIAS third AGAIN NODATA EXCLUSIVE IN 0
? RECCOUNT("spare"), FCOUNT("third"), SELECT("spare"), SELECT("third")
DECLARE SetWindowLong IN Win32Api AS _Sol_SetWindowLong INTEGER, INTEGER, INTEGER
? _Sol_SetWindowLong(1, 2, 0x00080000), TRANS(0XFF), INKEY(, "H"), DTOC(DATETIME(2026, 2, 9, 8, 30, 0), 1)
"#,
    );
    let root = script.0.parent().unwrap();
    fs::create_dir(root.join("Data")).unwrap();
    let (database, _) = dbf::create(&[
        ("OBJECTID", b'I', 4, 0),
        ("PARENTID", b'I', 4, 0),
        ("OBJECTTYPE", b'C', 10, 0),
        ("OBJECTNAME", b'C', 40, 0),
    ])
    .unwrap();
    fs::write(root.join("Data/testdata.dbc"), database).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\ntestdata.dbc\r\ntestdata.dbc\r\n1 2 2 3\r\n0 255 0 20260209"
    );
}

#[test]
fn stage_8a_form_init_stores_control_arrays_and_mutable_tree_nodes() {
    let script = Fixture::new("entry.prg", b"DO FORM dialog.scx\nREAD EVENTS");
    let root = script.0.parent().unwrap();
    let (table, memo) = object_pair_with_methods(&[
        [
            "form",
            "",
            "form",
            "Dialog",
            "",
            "Caption = 'Dialog'",
            r#"PROCEDURE Init
DIMENSION THIS.aIcon[1,2], THIS.myButtons[1]
THIS.aIcon[1,2] = "first"
i = 1
THIS.myButtons[i] = THIS.Controls[m.i]
DIMENSION THIS.myButtons[ALEN(THIS.myButtons) + 1]
? THIS.aIcon[1,2], ALEN(THIS.myButtons), VARTYPE(THIS.myButtons[1]), THIS.myButtons[1].BaseClass
Form::Activate
o = THIS.oleTree
o.ImageList = THIS.oleImages
o.object.nodes.clear()
oNode = o.nodes.add(, 1, "k", "Title", ,)
oNode.Image = "img"
oNode.Expanded = .T.
o.SelectedItem = oNode
o.Sorted = .T.
? o.SelectedItem.Key, oNode.Text, oNode.Image, oNode.Expanded, o.Sorted, VARTYPE(o.ImageList)
ENDPROC"#,
        ],
        [
            "commandbutton",
            "",
            "commandbutton",
            "Push",
            "Dialog",
            "",
            "",
        ],
        ["olecontrol", "", "olecontrol", "oleTree", "Dialog", "", ""],
        [
            "olecontrol",
            "",
            "olecontrol",
            "oleImages",
            "Dialog",
            "",
            "",
        ],
    ]);
    fs::write(root.join("dialog.scx"), table).unwrap();
    fs::write(root.join("dialog.sct"), memo).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\nfirst 2 O commandbutton\r\nk Title img .T. .T. O"
    );
}

#[test]
fn stage_9a_form_init_runs_scoped_procedure_classes_and_populates_live_properties() {
    let script = Fixture::new(
        "entry.prg",
        br#"
            regfile = HOME() + "samples\classes\registry.prg"
            SET PROCEDURE TO (m.regfile) ADDITIVE
            DO FORM dialog.scx
            READ EVENTS
        "#,
    );
    let root = script.0.parent().unwrap();
    fs::create_dir(root.join("Classes")).unwrap();
    fs::write(
        root.join("Classes/registry.prg"),
        br#"
            DEFINE CLASS Fixture AS Custom
                PROTECTED nKey = 7
                FUNCTION ReadValue
                    RETURN THIS.ApiValue() + THIS.nKey
                ENDFUNC
                HIDDEN FUNCTION ApiValue
                    DECLARE INTEGER mciSendString IN WinMM.DLL STRING cCmd, ;
                        STRING @cRet, INTEGER nLen, INTEGER hInst
                    buffer = ""
                    RETURN mciSendString("status", @buffer, 16, 0)
                ENDFUNC
            ENDDEFINE
        "#,
    )
    .unwrap();
    fs::write(root.join("Fixture.txt"), "sample").unwrap();
    let (table, memo) = object_pair_with_methods(&[[
        "form",
        "",
        "form",
        "Dialog",
        "",
        "Caption = 'Dialog'\noCollection = .NULL.\noFixture = .NULL.",
        r#"PROCEDURE Init
            THIS.oCollection = CREATEOBJECT("Collection")
            THIS.oCollection.Add("entry")
            THIS.oFixture = CREATEOBJECT("Fixture")
            ? THIS.oCollection.Item(1), THIS.oFixture.ReadValue(), VARTYPE(THIS.myButtons[1])
            CREATE CURSOR stock (id I, label C(10))
            INSERT INTO stock VALUES (2, "second")
            INSERT INTO stock VALUES (1, "first")
            ? AFIELDS(THIS.aStruct), AMEMBERS(THIS.aProps, THIS) > 0, ADIR(THIS.aFiles, "Fixture.txt"), THIS.aFiles[1,1]
            SELECT id, label FROM stock ORDER BY id INTO ARRAY THISFORM.aRows
            ? ALEN(THIS.aRows, 2), ALLTRIM(THIS.aRows[1,2]), THIS.aRows[2,1] => 2, THIS.aRows[1,1] =< 1
            WAIT CLEAR
            ? DTOC("{^2026-01-15}", 1), EMPTY(SYS(2002, 1))
        ENDPROC"#,
    ]]);
    fs::write(root.join("dialog.scx"), table).unwrap();
    fs::write(root.join("dialog.sct"), memo).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\nentry 7 L\r\n2 .T. 1 FIXTURE.TXT\r\n2 first .T. .T.\r\n20260115 .T."
    );
}

#[test]
fn release_libraries_accepts_abbreviations_expressions_and_multiple_files() {
    let script = Fixture::new(
        "entry.prg",
        br#"
LOCAL path, other
m.path = "nested\alpha.prg"
m.other = "beta.prg"
SET PROCEDURE TO alpha.prg
SET PROCEDURE TO (m.path) ADDITIVE
SET PROCEDURE TO beta.prg ADDITIVE
SET PROCEDURE TO gamma.prg ADDITIVE
RELEASE PROC (m.path)
? SET("PROCEDURE")
RELEASE PROCEDURE alpha,(IIF(.T., m.other, "unused"))
? SET("PROCEDURE")
RELEASE PROCEDURES missing
RELEASE PROCEDUR "GAMMA.PRG"
? EMPTY(SET("PROCEDURE"))
SET CLASSLIB TO classes.prg
SET CLASSLIB TO extras.prg ADDITIVE
RELEASE CLASSLIB ("classes"),extras.prg
? EMPTY(SET("CLASSLIB"))
proc = 3
spare = 4
keep = 5
RELEASE proc, spare
? TYPE("m.proc"), TYPE("m.spare"), m.keep
RELEASE ALL
? TYPE("m.keep")
"#,
    );
    let root = script.0.parent().unwrap();
    fs::create_dir(root.join("nested")).unwrap();
    for file in ["alpha.prg", "nested/alpha.prg", "beta.prg", "gamma.prg"] {
        fs::write(root.join(file), "PROCEDURE Sample\nRETURN 1\nENDPROC").unwrap();
    }
    for file in ["classes.prg", "extras.prg"] {
        fs::write(root.join(file), "DEFINE CLASS Sample AS Custom\nENDDEFINE").unwrap();
    }
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\nalpha.prg,beta.prg,gamma.prg\r\ngamma.prg\r\n.T.\r\n.T.\r\nU U 5\r\nU"
    );
}

#[test]
fn application_alias_shares_autoyield_and_caption_with_vfp() {
    let script = Fixture::new(
        "entry.prg",
        br#"
? Application = _VFP, Application.AutoYield, Application.StartMode
_VFP.AutoYield = .F.
? application.AutoYield
Application.AutoYield = .T.
Application.Caption = "Updated"
? _VFP.AutoYield, _VFP.Caption
"#,
    );
    let result = script.invoke(&["run"], &[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n.T. .T. 0\r\n.F.\r\n.T. Updated");
}

#[test]
fn afont_populates_memory_arrays_with_font_names_and_sizes() {
    let script = Fixture::new(
        "entry.prg",
        br#"
=AFONT(aFonts)
? ALEN(aFonts), aFonts[1], aFonts[5]
? AFONT(aFonts, "Arial", 8, 0), ALEN(aFonts), aFonts[9]
? AFONT(aFonts, ""), ALEN(aFonts)
"#,
    );
    let result = script.invoke(&["run"], &[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\r\n5 Arial Times New Roman\r\n.T. 9 24\r\n.F. 9"
    );
}

#[test]
fn general_fields_read_as_empty_strings() {
    let script = Fixture::new(
        "entry.prg",
        br#"
CREATE CURSOR pictures (id I, photo G)
INSERT INTO pictures (id) VALUES (1)
GO TOP
? VARTYPE(pictures.photo), LEN(pictures.photo)
"#,
    );
    let result = script.invoke(&["run"], &[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\nC 0");
}

#[test]
fn form_init_populates_font_and_filtered_customer_arrays() {
    let script = Fixture::new("entry.prg", b"DO FORM dialog.scx\nREAD EVENTS");
    let root = script.0.parent().unwrap();
    let (table, memo) = object_pair_with_methods(&[[
        "form",
        "",
        "form",
        "Dialog",
        "",
        "Caption = 'Dialog'",
        r#"PROCEDURE Init
            LOCAL lcLow, lcHigh
            lcLow = "B"
            lcHigh = "C"
            ? AFONT(THIS.aFonts), ALEN(THIS.aFonts), THIS.aFonts[4]
            ? Application.ActiveForm.Name
            CREATE CURSOR customer (company C(10), cust_id I)
            INSERT INTO customer VALUES ("alpha", 1)
            INSERT INTO customer VALUES ("b", 2)
            INSERT INTO customer VALUES ("c", 3)
            INSERT INTO customer VALUES ("delta", 4)
            SELECT company, cust_id FROM customer ;
                WHERE UPPER(company) => lcLow AND UPPER(company) =< lcHigh ;
                INTO ARRAY THISFORM.aCustomers
            ? ALEN(THISFORM.aCustomers, 1), THISFORM.aCustomers[1,2], THISFORM.aCustomers[2,2]
        ENDPROC"#,
    ]]);
    fs::write(root.join("dialog.scx"), table).unwrap();
    fs::write(root.join("dialog.sct"), memo).unwrap();
    let result = script.invoke(&["run"], &["--data-dir", root.to_str().unwrap()]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n.T. 5 Tahoma\r\nDialog\r\n2 2 3");
}

#[test]
fn select_resolves_memory_values_after_join_columns() {
    let script = Fixture::new(
        "entry.prg",
        br#"
LOCAL threshold, label, day, stamp, enabled, absent
threshold = 2
label = "memory"
day = {^2026-01-15}
stamp = DATETIME(2026, 1, 15, 12, 0, 0)
enabled = .T.
absent = .NULL.
CREATE CURSOR items (id I, stamp T)
INSERT INTO items VALUES (1, DATETIME(2026, 1, 15, 10, 0, 0))
INSERT INTO items VALUES (2, DATETIME(2026, 1, 15, 14, 0, 0))
CREATE CURSOR labels (id I, label C(6))
INSERT INTO labels VALUES (1, "before")
INSERT INTO labels VALUES (2, "after")
SELECT ALLTRIM(label) AS field_label, m.label AS mem_label, day, m.stamp AS mem_stamp ;
    FROM items JOIN labels ON items.id = labels.id ;
    WHERE items.id >= threshold AND enabled AND absent IS NULL AND items.stamp >= m.stamp ;
    INTO ARRAY output
? ALEN(output, 1), output[1,1], output[1,2], output[1,3] = day, output[1,4] = stamp
SELECT m.stamp AS vm FROM items INTO CURSOR times
? times.vm = m.stamp
"#,
    );
    let result = script.invoke(&["run"], &[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\r\n1 after memory .T. .T.\r\n.T.");
}

#[test]
fn select_keeps_unknown_and_ambiguous_column_errors_with_memory_lookup() {
    for (condition, error) in [
        (".F. AND unknown = 1", "unknown SQL column UNKNOWN"),
        ("m.unknown = 1", "unknown SQL column M.UNKNOWN"),
        (
            "items.local_only = 1",
            "unknown SQL column ITEMS.LOCAL_ONLY",
        ),
        ("id = 2", "ambiguous SQL column ID"),
    ] {
        let source = format!(
            "LOCAL id, local_only\nid = 2\nlocal_only = 1\n\
             CREATE CURSOR items (id I)\nCREATE CURSOR labels (id I)\n\
             SELECT items.id FROM items JOIN labels ON items.id = labels.id \
             WHERE {condition} INTO ARRAY output"
        );
        let script = Fixture::new("entry.prg", source.as_bytes());
        let result = script.invoke(&["run"], &[]);
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(error),
            "{result:?}"
        );
    }
}
