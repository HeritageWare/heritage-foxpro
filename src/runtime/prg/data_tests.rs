use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::data_session::create_database_file;
use crate::{dbc, dbf};

use super::{CommandSession, Error, FileIo};

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().canonicalize().unwrap();
        loop {
            let suffix = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("heritage-runtime-{}-{suffix}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create test directory: {error}"),
            }
        }
    }

    fn run(&self, session: &mut CommandSession, source: &str) -> Result<String, Error> {
        let mut output = Vec::new();
        session.run_program(
            source,
            None,
            Some(FileIo::new(&self.0).unwrap()),
            &mut output,
        )?;
        Ok(String::from_utf8(output).unwrap())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn creates_switches_closes_and_reopens_database_containers() {
    let workspace = Workspace::new();
    let mut session = CommandSession::default();
    let first = workspace.0.join("firstdb.dbc");
    let output = workspace
        .run(
            &mut session,
            r#"
CREATE TABLE freeitems (id I)
SELECT 2
CREATE DATABASE firstdb
? DBC()
CREATE TABLE customers (id I)
INSERT INTO customers VALUES (7)
? id
CREATE DATABASE "other db.DBC"
SELECT 3
CREATE TABLE otheritems (id I)
SET DATABASE TO firstdb
CLOSE DATABASES
? EMPTY(DBC()), SELECT("customers"), SELECT("otheritems"), SELECT("freeitems")
OPEN DATABASE firstdb EXCLUSIVE
? JUSTFNAME(DBC())
SET DATABASE TO "other db"
? JUSTFNAME(DBC())
SET DATABASE TO
? EMPTY(DBC())
OPEN DATABASE firstdb SHARED NOUPDATE VALIDATE
"#,
        )
        .unwrap();
    assert_eq!(
        output,
        format!(
            "\r\n{}\r\n7\r\n.T. 0 3 1\r\nfirstdb.dbc\r\nother db.DBC\r\n.T.",
            first.display()
        )
    );
    let data = session.data_session();
    assert_eq!(data.active_database(), Some(first.clone()));
    let bytes = fs::read(&first).unwrap();
    let memo = fs::read(first.with_extension("dct")).unwrap();
    let table = dbf::Table::parse(&bytes).unwrap();
    assert_eq!(table.table_flags, 0x07);
    assert_eq!(table.record_count, 5);
    assert_eq!(
        table
            .fields
            .iter()
            .map(|field| (field.name.as_str(), char::from(field.kind), field.width))
            .collect::<Vec<_>>(),
        [
            ("OBJECTID", 'I', 4),
            ("PARENTID", 'I', 4),
            ("OBJECTTYPE", 'C', 10),
            ("OBJECTNAME", 'C', 128),
            ("PROPERTY", 'M', 4),
            ("CODE", 'M', 4),
            ("RIINFO", 'C', 6),
            ("USER", 'M', 4),
        ]
    );
    assert_eq!(table.validate_memo(&memo), Ok(()));
    assert!(first.with_extension("dcx").is_file());
    assert!(dbc::parse(&bytes, &memo).unwrap().tables.is_empty());
    assert!(workspace.0.join("customers.dbf").is_file());
    workspace.run(&mut session, "CLOSE DATABASES ALL").unwrap();
    assert!(data.active_database().is_none());
    assert!(data.open_work_areas().is_empty());
    assert!(
        workspace
            .run(&mut session, "SET DATABASE TO firstdb")
            .is_err()
    );
    assert!(
        workspace
            .run(&mut session, "SET DATABASE TO 'other db'")
            .is_err()
    );
}

#[test]
fn database_creation_respects_scope_and_preserves_existing_files() {
    let parent = Workspace::new();
    let root = parent.0.join("root");
    fs::create_dir(&root).unwrap();
    let mut session = CommandSession::default();
    let mut run = |source: &str| {
        session.run_program(
            source,
            None,
            Some(FileIo::new(&root).unwrap()),
            &mut Vec::new(),
        )
    };
    let error = run("CREATE DATABASE ../escape").unwrap_err();
    assert!(error.message().contains("inside the selected workspace"));
    assert!(!parent.0.join("escape.dbc").exists());
    assert!(!parent.0.join("escape.dct").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&parent.0, root.join("link")).unwrap();
        assert!(run("CREATE DATABASE link/escape").is_err());
        assert!(!parent.0.join("escape.dbc").exists());
    }

    let path = root.join("Existing.dbc");
    let sidecar = path.with_extension("dct");
    fs::write(&sidecar, b"unrelated memo").unwrap();
    assert!(create_database_file(&path).is_err());
    assert!(!path.exists());
    assert!(!path.with_extension("dcx").exists());
    assert_eq!(fs::read(&sidecar).unwrap(), b"unrelated memo");
    fs::remove_file(&sidecar).unwrap();
    let index = path.with_extension("DCX");
    fs::write(&index, b"unrelated index").unwrap();
    assert!(create_database_file(&path).is_err());
    assert!(!path.exists());
    assert!(!sidecar.exists());
    assert_eq!(fs::read(&index).unwrap(), b"unrelated index");
    fs::remove_file(index).unwrap();
    create_database_file(&path).unwrap();
    let original = fs::read(&path).unwrap();
    assert!(run("CREATE DATABASE existing").is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    run("OPEN DATABASE existing").unwrap();
    assert_eq!(session.data_session().active_database(), Some(path));
}

#[test]
fn data_session_browses_and_persists_physical_records() {
    let workspace = Workspace::new();
    let mut session = CommandSession::default();
    workspace
        .run(
            &mut session,
            r#"
CREATE TABLE customers (name C(12), amount N(8,2), code I, active L, opened D, note M, stock B, rate Y, label V(8))
INSERT INTO customers (name, code) VALUES ("First", 1)
INDEX ON code TAG bycode
SELECT 2
CREATE CURSOR scratch (label C(8) NULL, code I NULL)
SET DELETED ON
"#,
        )
        .unwrap();
    let mut data = session.data_session();
    let page = data.browse_page("customers", 0, 1).unwrap();
    assert_eq!(page.alias, "CUSTOMERS");
    assert!(page.writable);
    assert_eq!(page.path, Some(workspace.0.join("customers.dbf")));
    assert_eq!((page.start, page.page_size, page.total), (0, 1, 1));
    assert_eq!(
        (
            page.fields[1].kind,
            page.fields[1].width,
            page.fields[1].decimals
        ),
        ('N', 8, 2)
    );
    assert_eq!(page.rows[0].recno, 1);
    assert_eq!(page.rows[0].values[0].as_deref(), Some("First"));

    assert_eq!(data.append_blank_in("CUSTOMERS").unwrap(), 2);
    for (name, value) in [
        ("name", "André"),
        ("amount", " -123.5 "),
        ("code", "42"),
        ("active", " true "),
        ("opened", "2024-02-29"),
        ("note", "A memo"),
        ("stock", "1.125"),
        ("rate", "-922337203685477.5808"),
        ("label", "West"),
    ] {
        data.edit_cell("customers", 2, name, value).unwrap();
    }
    assert!(data.toggle_delete_in("customers", 2).unwrap());
    assert_eq!(data.snapshot().selected.as_deref(), Some("SCRATCH"));
    let page = data.browse_page("CUSTOMERS", 1, 1).unwrap();
    assert_eq!((page.start, page.page_size, page.total), (1, 1, 2));
    assert_eq!(page.rows[0].recno, 2);
    assert!(page.rows[0].deleted);
    let values = &page.rows[0].values;
    assert_eq!(
        values.iter().map(Option::as_deref).collect::<Vec<_>>(),
        [
            "André",
            "-123.50",
            "42",
            ".T.",
            "2024-02-29",
            "A memo",
            "1.125",
            "-922337203685477.5808",
            "West"
        ]
        .map(Some)
    );
    assert!(
        data.browse_page("customers", usize::MAX, usize::MAX)
            .unwrap()
            .rows
            .is_empty()
    );
    let original = fs::read(workspace.0.join("customers.dbf")).unwrap();
    for (recno, name, value) in [
        (0, "name", "Invalid record"),
        (2, "missing", "Invalid field"),
        (2, "active", "neither"),
        (2, "opened", "20230229"),
        (2, "amount", "NaN"),
        (2, "code", "2147483648"),
        (2, "name", "wider than the field"),
    ] {
        assert!(data.edit_cell("customers", recno, name, value).is_err());
    }
    assert_eq!(
        fs::read(workspace.0.join("customers.dbf")).unwrap(),
        original
    );

    let mut reopened = CommandSession::default();
    let output = workspace
        .run(
            &mut reopened,
            "USE customers ORDER TAG bycode\nSEEK 42\n? RECNO(), DELETED(), code",
        )
        .unwrap();
    assert_eq!(output, "\r\n2 .T. 42");
    let mut reopened = reopened.data_session();
    assert_eq!(
        reopened.browse_page("customers", 1, 1).unwrap().rows,
        page.rows
    );
    assert!(!reopened.toggle_delete_in("customers", 2).unwrap());
    let bytes = fs::read(workspace.0.join("customers.dbf")).unwrap();
    assert!(
        !dbf::Table::parse(&bytes)
            .unwrap()
            .record(1)
            .unwrap()
            .deleted
    );
    reopened
        .edit_cell("customers", 2, "opened", "20000101")
        .unwrap();
    reopened.edit_cell("customers", 2, "opened", "").unwrap();
    reopened.edit_cell("customers", 2, "amount", "").unwrap();
    reopened.edit_cell("customers", 2, "active", "0").unwrap();
    let page = reopened.browse_page("customers", 1, 1).unwrap();
    assert_eq!(page.rows[0].values[1].as_deref(), Some(""));
    assert_eq!(page.rows[0].values[3].as_deref(), Some(".F."));
    assert_eq!(page.rows[0].values[4].as_deref(), Some(""));

    assert_eq!(data.append_blank_in("scratch").unwrap(), 1);
    data.edit_cell("scratch", 1, "label", "NULL").unwrap();
    data.edit_cell("scratch", 1, "code", ".NULL.").unwrap();
    let cursor = data.browse_page("scratch", 0, 1).unwrap();
    assert!(cursor.path.is_none());
    assert_eq!(cursor.rows[0].values, [Some("NULL".into()), None]);
    assert!(data.browse_page("no_alias", 0, 1).is_err());
}

#[test]
fn data_session_browses_read_only_aliases_without_writing() {
    let workspace = Workspace::new();
    let mut session = CommandSession::default();
    workspace
        .run(
            &mut session,
            "CREATE TABLE items (id I)\nINSERT INTO items VALUES (5)\nUSE items NOUPDATE ALIAS readonly",
        )
        .unwrap();
    let mut data = session.data_session();
    let page = data.browse_page("readonly", 0, 1).unwrap();
    assert!(!page.writable);
    assert_eq!(page.rows[0].values, [Some("5".into())]);
    assert!(data.edit_cell("readonly", 1, "id", "9").is_err());
    assert!(data.append_blank_in("readonly").is_err());
    assert!(data.toggle_delete_in("readonly", 1).is_err());
}

#[test]
fn data_session_publishes_only_when_the_work_area_is_safe_to_edit() {
    let workspace = Workspace::new();
    let mut session = CommandSession::default();
    workspace
        .run(
            &mut session,
            "CREATE TABLE items (id I)\nINSERT INTO items VALUES (1)\n=CURSORSETPROP('Buffering', 3)",
        )
        .unwrap();
    let mut data = session.data_session();
    let path = workspace.0.join("items.dbf");
    let before = fs::read(&path).unwrap();
    data.edit_cell("items", 1, "id", "2").unwrap();
    let published = fs::read(&path).unwrap();
    assert_ne!(before, published);

    workspace.run(&mut session, "REPLACE id WITH 3").unwrap();
    assert!(!data.browse_page("items", 0, 1).unwrap().writable);
    assert!(data.edit_cell("items", 1, "id", "4").is_err());
    assert_eq!(fs::read(&path).unwrap(), published);
    assert_eq!(
        data.browse_page("items", 0, 1).unwrap().rows[0].values,
        [Some("3".into())]
    );
    workspace
        .run(&mut session, "=TABLEREVERT()\nBEGIN TRANSACTION")
        .unwrap();
    assert!(!data.browse_page("items", 0, 1).unwrap().writable);
    assert!(data.append_blank_in("items").is_err());
    workspace.run(&mut session, "ROLLBACK").unwrap();
    assert_eq!(fs::read(&path).unwrap(), published);

    let mut another_session = CommandSession::default();
    workspace
        .run(&mut another_session, "USE items\nREPLACE id WITH 8")
        .unwrap();
    let external = fs::read(&path).unwrap();
    assert!(data.toggle_delete_in("items", 1).is_err());
    assert_eq!(fs::read(&path).unwrap(), external);
    assert!(!data.browse_page("items", 0, 1).unwrap().rows[0].deleted);
}
