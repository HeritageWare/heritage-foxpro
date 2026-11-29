//! Integration checks with independently authored fixed-width SQL inputs.
//! Cases use SET DELETED OFF unless a session explicitly enables it.

use heritage_foxpro::{
    data_session::DataSession,
    sql::{Catalog, Select, Value},
};

fn dbf(columns: &[(&str, u8, u8, u8)], records: &[&[u8]]) -> Vec<u8> {
    let header = 32 + columns.len() * 32 + 1 + 263;
    let width = 1 + columns
        .iter()
        .map(|column| usize::from(column.2))
        .sum::<usize>();
    let mut bytes = vec![0; header];
    bytes[0] = 0x30;
    bytes[4..8].copy_from_slice(&u32::try_from(records.len()).unwrap().to_le_bytes());
    bytes[8..10].copy_from_slice(&u16::try_from(header).unwrap().to_le_bytes());
    bytes[10..12].copy_from_slice(&u16::try_from(width).unwrap().to_le_bytes());
    let mut displacement = 1_u32;
    for (descriptor, (name, kind, column_width, scale)) in bytes[32..]
        .as_chunks_mut::<32>()
        .0
        .iter_mut()
        .zip(columns.iter().copied())
    {
        descriptor[..name.len()].copy_from_slice(name.as_bytes());
        descriptor[11] = kind;
        descriptor[12..16].copy_from_slice(&displacement.to_le_bytes());
        descriptor[16] = column_width;
        descriptor[17] = scale;
        displacement += u32::from(column_width);
    }
    bytes[32 + columns.len() * 32] = 0x0D;
    for record in records {
        assert_eq!(record.len(), width);
        bytes.extend_from_slice(record);
    }
    bytes
}

#[test]
fn joins_preserve_unmatched_rows_and_pad_text_as_stored() {
    let mut catalog = Catalog::default();
    let labels = dbf(&[("KEY", b'C', 2, 0)], &[b" A ", b" B ", b"*D "]);
    let places = dbf(&[("KEY", b'C', 1, 0)], &[b" A", b" C"]);
    catalog.insert_dbf(Some("demo"), "labels", &labels).unwrap();
    catalog.insert_dbf(Some("demo"), "places", &places).unwrap();
    let sql = "SELECT a.key, b.key FROM demo!labels AS a FULL JOIN places AS b ON a.key = b.key";
    let query = Select::parse(sql).unwrap();
    assert_eq!(query.tables(), ["LABELS", "PLACES"]);
    let session = DataSession::default();
    // SET DELETED OFF includes the marked unmatched row by default.
    let all = query.execute(&catalog).unwrap();
    assert_eq!(all.rows.len(), 4);
    assert!(
        all.rows
            .contains(&vec![Value::Text(b"D ".to_vec()), Value::Null])
    );
    session.set_deleted(true);
    let data = query.execute_in_session(&catalog, &session).unwrap();
    assert_eq!(data.columns[0].name, "KEY_A");
    assert_eq!(data.columns[1].name, "KEY_B");
    assert!(data.columns.iter().all(|column| column.nullable));
    assert_eq!(data.rows.len(), 3);
    for pair in [
        vec![Value::Text(b"A ".to_vec()), Value::Text(b"A".to_vec())],
        vec![Value::Text(b"B ".to_vec()), Value::Null],
        vec![Value::Null, Value::Text(b"C".to_vec())],
    ] {
        assert!(data.rows.contains(&pair), "{data:?}");
    }
}

#[test]
fn group_sums_preserve_currency_and_top_returns_sorted_rows() {
    let mut catalog = Catalog::default();
    let columns = [
        ("GROUPID", b'C', 1, 0),
        ("PRICE", b'Y', 8, 4),
        ("QTY", b'N', 2, 0),
    ];
    let row = |group: u8, price: i64, quantity: &[u8]| {
        let mut result = vec![b' ', group];
        result.extend_from_slice(&price.to_le_bytes());
        result.extend_from_slice(quantity);
        result
    };
    let a = row(b'A', 12345, b" 2");
    let b = row(b'B', 10000, b" 3");
    let c = row(b'A', -15, b" 1");
    catalog
        .insert_dbf(None, "items", &dbf(&columns, &[&a, &b, &c]))
        .unwrap();
    let query = Select::parse(
        "SELECT TOP 1 groupid,SUM(price*qty) FROM items GROUP BY groupid ORDER BY 2 ASC",
    )
    .unwrap();
    let result = query.execute(&catalog).unwrap();
    assert_eq!(result.columns[1].name, "SUM_EXP_2");
    assert_eq!(result.columns[1].kind, b'Y');
    assert!(!result.columns[1].nullable);
    assert_eq!(
        result.rows,
        [vec![Value::Text(b"A".to_vec()), Value::Currency(24675)]]
    );
}

#[test]
fn an_unresolved_qualification_reports_an_error() {
    let mut catalog = Catalog::default();
    catalog
        .insert_dbf(
            Some("local"),
            "parts",
            &dbf(&[("ID", b'C', 1, 0)], &[b" X"]),
        )
        .unwrap();
    assert!(
        Select::parse("SELECT id FROM other!parts")
            .unwrap()
            .execute(&catalog)
            .is_err()
    );
}

#[test]
fn where_filters_joined_rows_before_grouping() {
    let mut catalog = Catalog::default();
    let labels = dbf(
        &[("KEY", b'C', 2, 0), ("QTY", b'N', 2, 0)],
        &[b" A  1", b" A  3", b" B  9"],
    );
    let places = dbf(&[("KEY", b'C', 1, 0)], &[b" A"]);
    catalog.insert_dbf(None, "labels", &labels).unwrap();
    catalog.insert_dbf(None, "places", &places).unwrap();
    let result = Select::parse(
        "SELECT a.key, SUM(a.qty) FROM labels AS a LEFT JOIN places AS b ON a.key = b.key;
         WHERE b.key IS NOT NULL AND a.key = 'A' AND a.qty > -1.5 AND a.qty >= +2.;
         GROUP BY a.key",
    )
    .unwrap()
    .execute(&catalog)
    .unwrap();
    assert_eq!(
        result.rows,
        [vec![Value::Text(b"A ".to_vec()), Value::Number(30_000)]],
    );
}

#[test]
fn where_preserves_unknown_and_logical_precedence() {
    let mut catalog = Catalog::default();
    let labels = dbf(&[("KEY", b'C', 1, 0)], &[b" A", b" B"]);
    let places = dbf(&[("KEY", b'C', 1, 0)], &[b" A"]);
    catalog.insert_dbf(None, "labels", &labels).unwrap();
    catalog.insert_dbf(None, "places", &places).unwrap();
    for (predicate, keys) in [
        ("NOT b.key = 'A'", &b""[..]),
        ("b.key <> 'A'", b""),
        ("b.key IS NULL", b"B"),
        ("NOT b.key IS NOT NULL", b"B"),
        ("b.key = 'A' OR b.key IS NULL", b"AB"),
        ("b.key = 'A' OR .F. AND .NULL.", b"A"),
        ("(b.key = 'A' OR .F.) AND .NULL.", b""),
        ("NOT (.NULL. AND .F.)", b"AB"),
        ("NOT (.NULL. OR .T.)", b""),
        ("NULL OR .T.", b"AB"),
    ] {
        let source = format!(
            "SELECT a.key FROM labels AS a LEFT JOIN places AS b ON a.key = b.key
             WHERE {predicate} ORDER BY a.key",
        );
        let result = Select::parse(&source).unwrap().execute(&catalog).unwrap();
        let expected: Vec<_> = keys
            .iter()
            .map(|&key| vec![Value::Text(vec![key])])
            .collect();
        assert_eq!(result.rows, expected, "{predicate}");
    }
}

#[test]
fn where_preserves_literals_with_quotes_and_comment_markers() {
    let mut catalog = Catalog::default();
    let data = dbf(
        &[("NAME", b'C', 12, 0)],
        &[b" O'Neil&&--  ", b" Other       "],
    );
    catalog.insert_dbf(None, "people", &data).unwrap();
    let result = Select::parse(concat!(
        "SELECT name FROM people;\n",
        "WHERE name = 'O''Neil&&--' && trailing comment",
    ))
    .unwrap()
    .execute(&catalog)
    .unwrap();
    assert_eq!(result.rows, [vec![Value::Text(b"O'Neil&&--  ".to_vec())]]);
}

#[test]
fn where_binds_and_checks_even_an_empty_source() {
    let mut catalog = Catalog::default();
    catalog
        .insert_dbf(None, "empty", &dbf(&[("ID", b'C', 1, 0)], &[]))
        .unwrap();
    for (predicate, error) in [
        (".T. OR missing IS NULL", "unknown SQL column MISSING"),
        ("id = 1", "matching field types"),
        ("id", "logical expression"),
    ] {
        let source = format!("SELECT * FROM empty WHERE {predicate}");
        let error_message = Select::parse(&source)
            .unwrap()
            .execute(&catalog)
            .unwrap_err()
            .to_string();
        assert!(error_message.contains(error), "{error_message}");
    }
}

#[test]
fn having_filters_grouped_aggregates_after_where_and_before_order() {
    let mut catalog = Catalog::default();
    let sales = dbf(
        &[
            ("GRP", b'C', 1, 0),
            ("QTY", b'N', 3, 0),
            ("ACTIVE", b'L', 1, 0),
        ],
        &[b" A  3T", b" A  4T", b" A100F", b" B  5T", b" C  8T"],
    );
    catalog.insert_dbf(None, "sales", &sales).unwrap();

    let result = Select::parse(
        "SELECT TOP 1 grp AS category, SUM(qty) AS total FROM sales
         WHERE active GROUP BY grp HAVING total >= 6 AND category <> 'C' ORDER BY total DESC",
    )
    .unwrap()
    .execute(&catalog)
    .unwrap();
    assert_eq!(result.columns[0].name, "CATEGORY");
    assert_eq!(result.columns[1].name, "TOTAL");
    assert_eq!(
        result.rows,
        [vec![Value::Text(b"A".to_vec()), Value::Number(70_000)]],
    );

    let result = Select::parse(
        "SELECT grp FROM sales WHERE active GROUP BY grp HAVING SUM(qty) >= 6 ORDER BY grp",
    )
    .unwrap()
    .execute(&catalog)
    .unwrap();
    assert_eq!(
        result.rows,
        [
            vec![Value::Text(b"A".to_vec())],
            vec![Value::Text(b"C".to_vec())]
        ],
    );
}

#[test]
fn having_observes_unknown_aggregate_comparisons_and_outer_join_nulls() {
    let mut catalog = Catalog::default();
    let groups = dbf(&[("GRP", b'C', 1, 0)], &[b" A", b" B", b" C"]);
    let sales = dbf(
        &[("GRP", b'C', 1, 0), ("QTY", b'N', 1, 0)],
        &[b" A3", b" B8"],
    );
    catalog.insert_dbf(None, "groups", &groups).unwrap();
    catalog.insert_dbf(None, "sales", &sales).unwrap();

    for (condition, expected) in [
        ("NOT (SUM(s.qty) >= 6)", &b"A"[..]),
        ("SUM(s.qty) >= 6 OR SUM(s.qty) IS NULL", &b"BC"[..]),
        ("total >= 6 OR total IS NULL", &b"BC"[..]),
    ] {
        let query = format!(
            "SELECT g.grp, SUM(s.qty) AS total FROM groups AS g LEFT JOIN sales AS s
             ON g.grp = s.grp GROUP BY g.grp HAVING {condition} ORDER BY g.grp"
        );
        let data = Select::parse(&query).unwrap().execute(&catalog).unwrap();
        let actual = data
            .rows
            .iter()
            .map(|row| match &row[0] {
                Value::Text(group) => group[0],
                other => panic!("unexpected group: {other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{condition}");
        if expected.contains(&b'C') {
            assert_eq!(data.rows.last().unwrap()[1], Value::Null);
        }
    }
}

#[test]
fn having_without_group_by_filters_individual_rows_and_resolves_aliases() {
    let mut catalog = Catalog::default();
    let sales = dbf(
        &[("GRP", b'C', 1, 0), ("QTY", b'N', 1, 0)],
        &[b" A3", b" B8", b" C9"],
    );
    catalog.insert_dbf(None, "sales", &sales).unwrap();

    let data = Select::parse(
        "SELECT grp, qty AS amount FROM sales WHERE grp <> 'C' HAVING amount > 4 ORDER BY grp",
    )
    .unwrap()
    .execute(&catalog)
    .unwrap();
    assert_eq!(
        data.rows,
        [vec![Value::Text(b"B".to_vec()), Value::Number(80_000)]],
    );
}

#[test]
fn having_binds_before_evaluation_and_rejects_unsupported_grouping() {
    let mut catalog = Catalog::default();
    let sales = dbf(&[("GRP", b'C', 1, 0), ("QTY", b'N', 1, 0)], &[]);
    catalog.insert_dbf(None, "sales", &sales).unwrap();
    for (sql, expected) in [
        (
            "SELECT grp FROM sales GROUP BY grp HAVING .T. OR qty = 1",
            "must appear in GROUP BY",
        ),
        (
            "SELECT grp FROM sales GROUP BY grp HAVING SUM(grp) > 1",
            "SUM requires a numeric field",
        ),
        (
            "SELECT SUM(qty) FROM sales HAVING SUM(qty) > 1",
            "requires GROUP BY",
        ),
        (
            "SELECT grp FROM sales HAVING SUM(qty) > 1",
            "requires GROUP BY",
        ),
        (
            "SELECT grp FROM sales HAVING group_alias = 1",
            "unknown SQL column GROUP_ALIAS",
        ),
        (
            "SELECT grp AS duplicate, SUM(qty) AS duplicate FROM sales GROUP BY grp HAVING duplicate IS NULL",
            "duplicate SQL output alias",
        ),
    ] {
        let error = Select::parse(sql).unwrap().execute(&catalog).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let nested = format!(
        "SELECT grp FROM sales GROUP BY grp HAVING {}grp IS NOT NULL",
        "NOT ".repeat(64)
    );
    assert!(
        Select::parse(&nested)
            .err()
            .unwrap()
            .to_string()
            .contains("SQL HAVING predicate is nested too deeply"),
    );
}
