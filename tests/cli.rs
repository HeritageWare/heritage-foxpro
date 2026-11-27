//! Implementation and integration checks with independently authored inputs.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
