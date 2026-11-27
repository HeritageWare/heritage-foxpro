//! Integration checks with independently authored fixed-width SQL inputs.

use heritage_foxpro::sql::{Catalog, Select, Value};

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
    let data = query.execute(&catalog).unwrap();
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
