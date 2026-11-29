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

// Visual FoxPro 9.0 SP2 SQL aggregates from the published SELECT syntax,
// exercised with independently authored order and product tables.
#[test]
fn date_extrema_and_numeric_count_materialize_single_column_arrays() {
    use heritage_foxpro::prg::stdlib::arrays::ArrayValue;

    let mut catalog = Catalog::default();
    let orders = dbf(
        &[("ORDER_DATE", b'D', 8, 0)],
        &[b" 20240115", b"         ", b" 20231231", b" 20240229"],
    );
    let products = dbf(&[("PRODUCT_ID", b'N', 2, 0)], &[b"  1", b"  2", b"  2"]);
    catalog.insert_dbf(None, "orders", &orders).unwrap();
    catalog.insert_dbf(None, "products", &products).unwrap();

    let data = DataSession::default();
    for (source, name, kind, value) in [
        (
            "SELECT MIN(Orders.order_date) FROM orders WHERE !EMPTY(order_date) INTO ARRAY aDates1",
            "ADATES1",
            b'D',
            ArrayValue::Date(*b"20231231"),
        ),
        (
            "SELECT MAX(Orders.order_date) FROM orders WHERE !EMPTY(order_date) INTO ARRAY aDates2",
            "ADATES2",
            b'D',
            ArrayValue::Date(*b"20240229"),
        ),
        (
            "SELECT COUNT(product_id) FROM products INTO ARRAY aProdCount",
            "APRODCOUNT",
            b'N',
            ArrayValue::Number(3.0),
        ),
    ] {
        let result = Select::parse(source)
            .unwrap()
            .execute_for_host(&catalog, &data)
            .unwrap();
        assert_eq!(result.relation.columns[0].kind, kind);
        assert_eq!(result.relation.rows.len(), 1);
        let (target, array) = result.array.unwrap();
        assert_eq!(target, name);
        assert_eq!(array.get_1d(1).unwrap(), &value);
    }
}

#[test]
fn grouped_aggregates_keep_operand_types_in_a_cursor() {
    let mut catalog = Catalog::default();
    let row = |fields: &[u8], price: i64| {
        let mut record = fields.to_vec();
        record.extend_from_slice(&price.to_le_bytes());
        record
    };
    let a = row(b" A20240115Zed  2", 12_345);
    let b = row(b" A20231231Amy  1", -16);
    let c = row(b" B20240229Dan  4", 10_000);
    let orders = dbf(
        &[
            ("GRP", b'C', 1, 0),
            ("ORDER_DATE", b'D', 8, 0),
            ("LABEL", b'C', 4, 0),
            ("QTY", b'N', 2, 0),
            ("PRICE", b'Y', 8, 4),
        ],
        &[&a, &b, &c],
    );
    catalog.insert_dbf(None, "orders", &orders).unwrap();
    let query = Select::parse(
        "SELECT grp, MIN(order_date) AS first_date, MAX(order_date) AS last_date,
                MIN(label) AS first_name, MAX(label) AS last_name, MIN(qty) AS least_qty,
                MAX(price) AS high_price, SUM(price) AS amount, AVG(price) AS avg_price,
                SUM(qty) AS total_qty, AVG(qty) AS avg_qty, COUNT(order_date) AS date_count
         FROM orders GROUP BY grp HAVING COUNT(*) >= 1
         ORDER BY MIN(order_date) DESC INTO CURSOR summary",
    )
    .unwrap();
    let data = DataSession::default();
    let result = query.execute_in_session(&catalog, &data).unwrap();
    assert_eq!(
        result
            .columns
            .iter()
            .map(|col| col.kind)
            .collect::<Vec<_>>(),
        b"CDDCCNYYYNNN"
    );
    assert_eq!(
        result.rows,
        [
            vec![
                Value::Text(b"B".to_vec()),
                Value::Date(*b"20240229"),
                Value::Date(*b"20240229"),
                Value::Text(b"Dan ".to_vec()),
                Value::Text(b"Dan ".to_vec()),
                Value::Number(40_000),
                Value::Currency(10_000),
                Value::Currency(10_000),
                Value::Currency(10_000),
                Value::Number(40_000),
                Value::Number(40_000),
                Value::Number(10_000),
            ],
            vec![
                Value::Text(b"A".to_vec()),
                Value::Date(*b"20231231"),
                Value::Date(*b"20240115"),
                Value::Text(b"Amy ".to_vec()),
                Value::Text(b"Zed ".to_vec()),
                Value::Number(10_000),
                Value::Currency(12_345),
                Value::Currency(12_329),
                Value::Currency(6_165),
                Value::Number(30_000),
                Value::Number(15_000),
                Value::Number(20_000),
            ],
        ]
    );
    let alias = query.cursor_alias().unwrap();
    result.bind_cursor(&data, alias).unwrap();
    let cursor = data.table(alias).unwrap();
    let record = cursor.record(1).unwrap();
    assert_eq!(
        record.value(&cursor.fields[1]).unwrap(),
        heritage_foxpro::dbf::Value::Bytes(b"20231231")
    );
    assert_eq!(
        record.value(&cursor.fields[8]).unwrap(),
        heritage_foxpro::dbf::Value::Currency(6_165)
    );
}

#[test]
fn aggregate_expressions_skip_nulls_and_handle_empty_inputs() {
    let mut catalog = Catalog::default();
    let items = dbf(
        &[("ID", b'N', 1, 0), ("LABEL", b'C', 1, 0)],
        &[b" 1b", b" 2A", b" 3c"],
    );
    catalog.insert_dbf(None, "items", &items).unwrap();
    let result = select(
        "SELECT COUNT(IIF(id = 2, NULL, id)), COUNT(NULL), COUNT(*),
                SUM(IIF(id = 2, NULL, id) * 2), AVG(IIF(id = 2, NULL, id) * 2),
                MIN(UPPER(label)), MAX(IIF(id = 3, NULL, id))
         FROM items",
        &catalog,
    );
    assert_eq!(
        result.rows,
        [vec![
            Value::Number(20_000),
            Value::Number(0),
            Value::Number(30_000),
            Value::Number(80_000),
            Value::Number(40_000),
            Value::Text(b"A".to_vec()),
            Value::Number(20_000),
        ]]
    );

    let result = select(
        "SELECT MIN(CAST(NULL AS D)), MAX(id), SUM(NULL), AVG(id), COUNT(id), COUNT(*)
         FROM items WHERE .F.",
        &catalog,
    );
    assert_eq!(result.columns[0].kind, b'D');
    assert_eq!(
        result.rows,
        [vec![
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Number(0),
            Value::Number(0),
        ]]
    );
    for (source, error) in [
        ("SELECT AVG(label) FROM items", "requires a numeric field"),
        ("SELECT MIN(MAX(id)) FROM items", "nested aggregates"),
    ] {
        let error_text = Select::parse(source)
            .unwrap()
            .execute(&catalog)
            .unwrap_err()
            .to_string();
        assert!(error_text.contains(error), "{error_text}");
    }
    assert!(Select::parse("SELECT id FROM items WHERE MIN(id) = 1").is_err());
}

#[test]
fn inclusive_comparison_synonyms_filter_rows_into_dotted_arrays() {
    use heritage_foxpro::{prg::stdlib::arrays::ArrayValue, sql::Destination};

    let mut catalog = Catalog::default();
    let customers = dbf(
        &[
            ("COMPANY", b'C', 1, 0),
            ("PHONE", b'C', 1, 0),
            ("ID", b'N', 1, 0),
        ],
        &[b" D44", b" C33", b" A11", b" B22"],
    );
    catalog.insert_dbf(None, "customer", &customers).unwrap();
    let result = select(
        "SELECT id FROM customer WHERE id=>2 AND id=<3 ORDER BY id",
        &catalog,
    );
    assert_eq!(
        result.rows,
        [vec![Value::Number(20_000)], vec![Value::Number(30_000)]]
    );

    let query = Select::parse(
        "SELECT company, phone FROM customer ;
         WHERE company <= 'C' AND company => 'B' ;
         ORDER BY company ;
         INTO ARRAY THISFORM.aCustomers",
    )
    .unwrap();
    assert_eq!(
        query.options().destination,
        Some(Destination::Array("THISFORM.ACUSTOMERS".into()))
    );
    let result = query
        .execute_for_host(&catalog, &DataSession::default())
        .unwrap();
    let (name, array) = result.array.unwrap();
    assert_eq!(name, "THISFORM.ACUSTOMERS");
    assert_eq!(result.relation.rows.len(), 2);
    assert_eq!(array.get_2d(1, 1).unwrap(), &ArrayValue::from("B"));
    assert_eq!(array.get_2d(2, 2).unwrap(), &ArrayValue::from("3"));

    let query = Select::parse("SELECT company FROM customer INTO ARRAY m.aRows").unwrap();
    assert_eq!(
        query.options().destination,
        Some(Destination::Array("M.AROWS".into()))
    );
    for invalid in ["THISFORM.", "THISFORM..aCustomers"] {
        assert!(
            Select::parse(&format!(
                "SELECT company FROM customer INTO ARRAY {invalid}"
            ))
            .is_err()
        );
    }
}

#[test]
fn datetime_projection_preserves_dbf_milliseconds_and_array_seconds() {
    use heritage_foxpro::{dbf, prg::stdlib::arrays::ArrayValue};

    let day = 2_460_370_i32.to_le_bytes(); // 2024-02-29
    let record = |milliseconds: u32| {
        let mut bytes = [b' '; 9];
        bytes[1..5].copy_from_slice(&day);
        bytes[5..].copy_from_slice(&milliseconds.to_le_bytes());
        bytes
    };
    let earlier = record(3_600_100);
    let later = record(3_600_900);
    let source = self::dbf(&[("STAMP", b'T', 8, 0)], &[&later, &earlier]);
    let mut catalog = Catalog::default();
    catalog.insert_dbf(None, "events", &source).unwrap();
    let relation = select("SELECT stamp FROM events ORDER BY stamp", &catalog);
    assert_eq!(relation.columns[0].kind, b'T');
    assert_eq!(relation.columns[0].width, 8);

    let array = relation.to_array().unwrap().unwrap();
    assert_eq!(
        array.get_1d(1).unwrap(),
        &ArrayValue::DateTime(*b"20240229010000")
    );
    let bytes = relation.to_dbf().unwrap();
    let table = dbf::Table::parse(&bytes).unwrap();
    for (row, source) in table.records().zip([earlier, later]) {
        assert_eq!(
            row.value(&table.fields[0]).unwrap(),
            dbf::Value::Bytes(&source[1..])
        );
    }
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

fn select(source: &str, catalog: &Catalog) -> heritage_foxpro::sql::Relation {
    Select::parse(source).unwrap().execute(catalog).unwrap()
}

#[test]
fn distinct_deduplicates_projected_values_before_top() {
    let mut catalog = Catalog::default();
    let codes = dbf(
        &[("CODE", b'C', 3, 0), ("ID", b'N', 1, 0)],
        &[b" A  1", b" A  2", b" B  2", b" a  1", b" C  1"],
    );
    catalog.insert_dbf(None, "codes", &codes).unwrap();
    for query in [
        "SELECT DISTINCT TOP 50 PERCENT code FROM codes ORDER BY code",
        "SELECT TOP 50.00 PERCENT DISTINCT code FROM codes ORDER BY code",
    ] {
        let result = select(query, &catalog);
        assert_eq!(
            result.rows,
            [
                vec![Value::Text(b"A  ".to_vec())],
                vec![Value::Text(b"B  ".to_vec())]
            ],
        );
    }
    for query in [
        "SELECT ALL TOP 2 code FROM codes ORDER BY code",
        "SELECT TOP 2 ALL code FROM codes ORDER BY code",
    ] {
        let result = select(query, &catalog);
        assert_eq!(result.rows, vec![vec![Value::Text(b"A  ".to_vec())]; 2]);
    }
    let pairs = select("SELECT DISTINCT code, id FROM codes", &catalog);
    assert_eq!(pairs.rows.len(), 5);
    let rounded = select(
        "SELECT TOP 50.01 PERCENT DISTINCT code FROM codes ORDER BY 1",
        &catalog,
    );
    assert_eq!(rounded.rows.len(), 3);
}

#[test]
fn union_uses_first_projection_names_and_respects_all_at_each_boundary() {
    let mut catalog = Catalog::default();
    catalog
        .insert_dbf(
            None,
            "short",
            &dbf(&[("CODE", b'C', 1, 0)], &[b" A", b" A", b" B"]),
        )
        .unwrap();
    catalog
        .insert_dbf(
            None,
            "wide",
            &dbf(&[("KEY", b'C', 3, 0)], &[b" A  ", b" C  "]),
        )
        .unwrap();

    let statement = "SELECT code AS key FROM short UNION SELECT key FROM wide
                     UNION ALL SELECT key FROM wide ORDER BY key DESC
                     INTO CURSOR result NOFILTER READWRITE";
    let query = Select::parse(statement).unwrap();
    assert_eq!(query.tables(), ["SHORT", "WIDE"]);
    assert_eq!(query.cursor_alias(), Some("RESULT"));
    let result = query.execute(&catalog).unwrap();
    assert_eq!(result.columns[0].name, "KEY");
    assert_eq!(result.columns[0].width, 3);
    assert_eq!(
        result.rows,
        [b"C  ".as_slice(), b"C  ", b"B", b"A", b"A  "]
            .map(|text| vec![Value::Text(text.to_vec())]),
    );

    let result = select(
        "SELECT code FROM short UNION ALL SELECT key FROM wide
         UNION DISTINCT SELECT NULL FROM wide ORDER BY 1",
        &catalog,
    );
    assert!(result.columns[0].nullable);
    assert_eq!(
        result.rows,
        [
            vec![Value::Null],
            vec![Value::Text(b"A".to_vec())],
            vec![Value::Text(b"B".to_vec())],
            vec![Value::Text(b"C  ".to_vec())],
        ]
    );

    for (query, expected) in [
        (
            "SELECT code FROM short UNION SELECT key,key FROM wide",
            "column counts differ",
        ),
        (
            "SELECT code FROM short UNION SELECT 1 FROM wide",
            "column types",
        ),
        (
            "SELECT code FROM short UNION SELECT key FROM wide ORDER BY key",
            "unknown SQL column KEY",
        ),
    ] {
        let error = Select::parse(query).unwrap().execute(&catalog).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn sql_predicates_preserve_nulls_and_evaluate_on_windows_1252_text() {
    let mut catalog = Catalog::default();
    let people = dbf(
        &[("NAME", b'C', 4, 0), ("ID", b'N', 1, 0)],
        &[b" Abe 1", b" Ann 2", b" Bob 3", b" \xC9va 4", b"     5"],
    );
    catalog.insert_dbf(None, "people", &people).unwrap();
    for (predicate, expected) in [
        ("name LIKE 'Ab_' AND id BETWEEN 1 AND 2", &[1][..]),
        ("name NOT LIKE 'A%' AND id NOT BETWEEN 4 AND 5", &[3][..]),
        ("name LIKE '_va' AND id IN (2, 4, NULL)", &[4][..]),
        ("id NOT IN (1, NULL)", &[][..]),
        ("id IN (1, NULL) OR id BETWEEN NULL AND 2", &[1][..]),
        ("NOT (id BETWEEN NULL AND 2)", &[3, 4, 5][..]),
        ("NULL NOT LIKE '%'", &[][..]),
        ("EMPTY(name) OR NOT EMPTY(NULL) AND .F.", &[5][..]),
    ] {
        let query = format!("SELECT id FROM people WHERE {predicate} ORDER BY 1");
        let result = select(&query, &catalog);
        let expected = expected
            .iter()
            .map(|&id| vec![Value::Number(id * 10_000)])
            .collect::<Vec<_>>();
        assert_eq!(result.rows, expected, "{predicate}");
    }
    let result = select(
        "SELECT name LIKE 'A%' AS matches, id IN (2, NULL) AS included FROM people
         WHERE id <= 2 ORDER BY 2 DESC",
        &catalog,
    );
    assert_eq!(
        result.rows,
        [
            vec![Value::Logical(true), Value::Logical(true)],
            vec![Value::Logical(true), Value::Null]
        ],
    );
}

#[test]
fn cast_preserves_result_types_and_scalar_functions_work_across_clauses() {
    let mut catalog = Catalog::default();
    let data = dbf(
        &[("NAME", b'C', 4, 0), ("QTY", b'N', 4, 2)],
        &[b" Abe 1.25", b" Ann 2.50", b" Bob 3.75"],
    );
    catalog.insert_dbf(None, "people", &data).unwrap();
    let result = select(
        "SELECT CAST(UPPER(LEFT(name, 2)) AS C(3)) AS prefix,
                CAST(LOWER(RIGHT(ALLTRIM(name), 2)) AS V(5)) AS tail,
                CAST(qty AS N(6,1)) AS rounded, CAST(qty AS I) AS whole,
                CAST('2024-02-29' AS D) AS day, CAST('YES' AS L) AS flag,
                CAST('922337203685477.5807' AS Y) AS amount
         FROM people WHERE SUBSTR(name, 1, 1) LIKE 'A'
         HAVING NVL(rounded, 0) BETWEEN 1 AND 3
         ORDER BY LOWER(name) DESC",
        &catalog,
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|col| col.kind)
            .collect::<Vec<_>>(),
        b"CVNIDLY"
    );
    assert_eq!((result.columns[2].width, result.columns[2].scale), (6, 1));
    assert_eq!(
        result.rows,
        [
            vec![
                Value::Text(b"AN ".to_vec()),
                Value::Text(b"nn".to_vec()),
                Value::Number(25_000),
                Value::Number(30_000),
                Value::Date(*b"20240229"),
                Value::Logical(true),
                Value::Currency(i64::MAX),
            ],
            vec![
                Value::Text(b"AB ".to_vec()),
                Value::Text(b"be".to_vec()),
                Value::Number(13_000),
                Value::Number(10_000),
                Value::Date(*b"20240229"),
                Value::Logical(true),
                Value::Currency(i64::MAX),
            ],
        ]
    );
    let result = select(
        "SELECT ICASE(SUM(qty) > 3, CAST(SUM(qty) AS I), 0) AS total,
                NVL(NULL, ALLTRIM(name)) AS label
         FROM people GROUP BY name
         HAVING NOT EMPTY(label) ORDER BY total DESC, LOWER(label)",
        &catalog,
    );
    assert_eq!(
        result.rows,
        [
            vec![Value::Number(40_000), Value::Text(b"Bob".to_vec())],
            vec![Value::Number(0), Value::Text(b"Abe".to_vec())],
            vec![Value::Number(0), Value::Text(b"Ann".to_vec())],
        ]
    );
    let result = select(
        "SELECT ICASE(.T., CAST(NULL AS I), .F., CAST('99999999999' AS I), 0)
         FROM people WHERE name = 'Abe'",
        &catalog,
    );
    assert_eq!(result.rows, [vec![Value::Null]]);
}

#[test]
fn destinations_expose_options_and_materialize_typed_results() {
    use heritage_foxpro::{
        dbf::Table,
        prg::stdlib::arrays::{ArrayValue, alen},
        sql::{Destination, QueryOutput},
    };

    let mut catalog = Catalog::default();
    let data = dbf(&[("NAME", b'C', 4, 0)], &[b" Abe ", b" Ann "]);
    catalog.insert_dbf(None, "people", &data).unwrap();

    let source = "SELECT DISTINCT ALLTRIM(name) AS longfieldname, CAST(NULL AS I) AS absent ;
                  FROM people; && continued
                  * QPR heading
                  ORDER BY 1;
                  PREFERENCE 'Stored Layout' NOWAIT NOCONSOLE ;
                  INTO CURSOR result READWRITE PLAIN NOFILTER; && trailing
                  NOTE Generated query";
    let query = Select::parse(source).unwrap();
    let options = query.options();
    assert_eq!(options.preference.as_deref(), Some("Stored Layout"));
    assert!(options.no_wait && options.no_console && options.plain);
    assert!(options.read_write && options.no_filter);
    let data = DataSession::default();
    let result = query.execute_in_session(&catalog, &data).unwrap();
    result
        .bind_cursor(&data, query.cursor_alias().unwrap())
        .unwrap();
    let cursor = data.table("result").unwrap();
    assert_eq!(cursor.fields[0].name, "LONGFIELDNAME");
    assert_eq!(cursor.record_count, 2);
    assert!(cursor.fields[1].nullable());
    assert_eq!(data.snapshot().selected.as_deref(), Some("RESULT"));

    let array_query = Select::parse("SELECT name, NULL FROM people INTO ARRAY Matches").unwrap();
    assert_eq!(
        array_query.options().destination,
        Some(Destination::Array("MATCHES".into()))
    );
    let array_result = array_query.execute_for_host(&catalog, &data).unwrap();
    let (name, array) = array_result.array.unwrap();
    assert_eq!(name, "MATCHES");
    assert_eq!(alen(&array, Some(1)).unwrap(), 2);
    assert_eq!(alen(&array, Some(2)).unwrap(), 2);
    assert_eq!(array.get_2d(1, 1).unwrap(), &ArrayValue::from("Abe "));
    assert_eq!(array.get_2d(1, 2).unwrap(), &ArrayValue::Null);
    let single = select("SELECT name FROM people INTO ARRAY names", &catalog);
    assert_eq!(
        alen(&single.to_array().unwrap().unwrap(), Some(2)).unwrap(),
        0
    );
    let empty = select(
        "SELECT name FROM people WHERE .F. INTO ARRAY names",
        &catalog,
    );
    assert!(empty.to_array().unwrap().is_none());

    let bytes = result.to_dbf().unwrap();
    let table = Table::parse(&bytes).unwrap();
    assert_eq!(table.fields[0].name, "LONGFIELDN");
    assert_eq!(table.fields[1].kind, b'I');
    assert_eq!(table.record_count, 2);
    assert_eq!(
        table.record(0).unwrap().value(&table.fields[1]).unwrap(),
        heritage_foxpro::dbf::Value::Null
    );

    let table_query = Select::parse(
        "SELECT name FROM people INTO TABLE output.dbf DATABASE 'data.dbc' NAME [Long Name]",
    )
    .unwrap();
    assert_eq!(
        table_query.options().destination,
        Some(Destination::Table {
            file: "output.dbf".into(),
            database: Some("data.dbc".into()),
            name: Some("Long Name".into()),
        })
    );
    for (clause, output) in [
        ("TO PRINTER PROMPT", QueryOutput::Printer { prompt: true }),
        ("TO SCREEN", QueryOutput::Screen),
        (
            "TO FILE export.txt ADDITIVE",
            QueryOutput::File {
                file: "export.txt".into(),
                additive: true,
            },
        ),
    ] {
        let source = format!("SELECT name FROM people PLAIN {clause} NOCONSOLE");
        assert_eq!(
            Select::parse(&source).unwrap().options().output,
            Some(output)
        );
    }
}

#[test]
fn qpr_cli_executes_destinations_and_continuations() {
    use std::{fs, path::PathBuf, process::Command};

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let directory = Fixture(std::env::temp_dir().join(format!(
        "heritage-foxpro-sql-destinations-{}",
        std::process::id()
    )));
    fs::create_dir(&directory.0).unwrap();
    fs::write(
        directory.0.join("people.dbf"),
        dbf(&[("NAME", b'C', 3, 0)], &[b" Ann", b" Abe", b" Abe"]),
    )
    .unwrap();
    let path = directory.0.join("people.qpr");
    let run = |source: &str| {
        fs::write(&path, source).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_heritage-foxpro"))
            .args(["sql", "query"])
            .arg(&path)
            .arg("--data-dir")
            .arg(&directory.0)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let output = run(concat!(
        "* Independently authored query\r\n",
        "SELECT DISTINCT name FROM people; && continued\r\n",
        "ORDER BY 1 INTO DBF [result with spaces] NOCONSOLE PLAIN;\r\n",
        "NOTE end of query\r\n",
    ));
    assert!(output.ends_with("VAbe\nVAnn\n"), "{output:?}");
    let bytes = fs::read(directory.0.join("result with spaces.dbf")).unwrap();
    let table = heritage_foxpro::dbf::Table::parse(&bytes).unwrap();
    assert_eq!(table.record_count, 2);

    assert_eq!(
        run("SELECT DISTINCT name FROM people ORDER BY 1 INTO CURSOR Found READWRITE NOFILTER"),
        output,
    );
    assert_eq!(
        run(
            "SELECT DISTINCT name FROM people ORDER BY 1 INTO ARRAY Found PREFERENCE layout NOWAIT"
        ),
        output,
    );
    assert!(!directory.0.join("ignored.txt").exists());
    for clause in ["", " ADDITIVE"] {
        let source = format!(
            "SELECT DISTINCT name FROM people ORDER BY 1 PLAIN TO FILE results.txt{clause}"
        );
        assert_eq!(run(&source), output);
    }
    assert_eq!(
        fs::read(directory.0.join("results.txt")).unwrap(),
        b"VAbe\nVAnn\nVAbe\nVAnn\n",
    );
}
