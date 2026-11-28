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
fn sql_html_exports_actual_rows_and_escapes_table_values() {
    let query = Fixture::new("view.qpr", b"SELECT NAME, TOTAL FROM report");
    let folder = query.0.parent().unwrap();
    let original = folder.join("RePoRt.DBF");
    let mut bytes = synthetic_table();
    const DATA: usize = 32 + 2 * 32 + 1 + 263;
    bytes[DATA + 1..DATA + 4].copy_from_slice(b"<&>");
    fs::write(&original, &bytes).unwrap();

    let output = query.invoke(
        &["sql", "query"],
        &["--data-dir", folder.to_str().unwrap(), "--format", "html"],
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
    assert_eq!(fs::read(file).unwrap(), data);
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
    assert!(submit(origin, "? answer + 1").contains(r#"{"output":"\r\n42","error":null}"#));
}

const DESIGNER_LOCK: &str = ".heritage-foxpro-designer.lock";

fn designer_project_fixture() -> Fixture {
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

    let (scx, sct) = object_pair(&[["form", "", "form", "Demo", "", "Caption = \"Before\""]]);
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

fn form_caption(scx: &[u8], sct: &[u8]) -> String {
    heritage_foxpro::forms::indexed_objects(scx, sct, false).unwrap()[0]
        .1
        .properties["caption"]
        .clone()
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
