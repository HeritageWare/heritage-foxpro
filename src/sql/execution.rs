use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::parser::*;
use super::{Column, QueryTables, Relation, Value, VariableLookup};
use crate::data_session::EngineBehavior;
use crate::prg::stdlib::arrays::ArrayValue;
use crate::prg::stdlib::{filesys, math_date, strings, xml_cursor};
use crate::text::{decode_windows_1252, encode_windows_1252};

const MAX_ROWS: usize = 1_000_000;
const MAX_COLUMNS: usize = 4_096;
const MAX_CELLS: usize = 2_000_000;
const MAX_WORK: usize = 128 * 1024 * 1024;
const MAX_RESULT_TEXT: usize = 32 * 1024 * 1024;
const DECIMAL_UNIT: i128 = 10_000;

pub(super) fn execute(
    query: &Query,
    catalog: &QueryTables,
    behavior: EngineBehavior,
    variables: Option<&VariableLookup<'_>>,
) -> Result<Relation, String> {
    let mut budget = Budget(MAX_WORK);
    if query.unions.is_empty() {
        let mut relation = execute_core(
            &query.first,
            catalog,
            &query.order_by,
            behavior,
            variables,
            &mut budget,
        )?;
        resolve_null_columns(&mut relation.columns);
        return Ok(relation);
    }

    let mut relation = execute_core(&query.first, catalog, &[], behavior, variables, &mut budget)?;
    for (all, operand) in &query.unions {
        let right = execute_core(operand, catalog, &[], behavior, variables, &mut budget)?;
        if relation.columns.len() != right.columns.len() {
            return Err("SQL UNION column counts differ".into());
        }
        for (left, right) in relation.columns.iter_mut().zip(&right.columns) {
            *left = merge_types(left, right)
                .map_err(|_| format!("incompatible SQL UNION column types for {}", left.name))?;
        }
        check_shape(
            relation.rows.len() + right.rows.len(),
            relation.columns.len(),
        )?;
        relation.rows.extend(right.rows);
        if !all {
            let keep = distinct_mask(relation.rows.iter().map(|row| row.iter()), &mut budget)?;
            retain_mask(&mut relation.rows, keep);
        }
        check_result_text(relation.rows.iter().flatten())?;
    }
    for row in &mut relation.rows {
        for (value, column) in row.iter_mut().zip(&relation.columns) {
            normalize_number(value, column.kind)?;
        }
    }

    if !query.order_by.is_empty() {
        let fields = relation
            .columns
            .iter()
            .cloned()
            .map(|column| Field { table: "", column })
            .collect::<Vec<_>>();
        let order = bind_order(&query.order_by, &fields, &relation.columns, &mut |expr| {
            bind_expression(expr, &mut |atom| match atom {
                Scalar::Column(column) => Ok(source_column(&fields, resolve(&fields, column)?)),
                _ => Err("SQL UNION ORDER BY requires result columns".into()),
            })
        })?;
        check_shape(relation.rows.len(), relation.columns.len() + order.len())?;
        let mut sorted = relation
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let input = row.iter().collect::<Vec<_>>();
                let keys = sort_keys(&order, Some(&input), &[], &[], &mut budget)?;
                Ok((keys, index))
            })
            .collect::<Result<Vec<_>, String>>()?;
        budget.sort(
            sorted.iter().map(|(keys, _)| keys.as_slice()),
            sorted.len(),
            order.len(),
        )?;
        sorted.sort_by(|(left, _), (right, _)| compare_keys(left, right, &order));
        let indices = sorted
            .into_iter()
            .map(|(_, index)| index)
            .collect::<Vec<_>>();
        let mut rows = relation.rows.into_iter().map(Some).collect::<Vec<_>>();
        relation.rows = indices
            .into_iter()
            .map(|index| rows[index].take().unwrap())
            .collect();
    }

    resolve_null_columns(&mut relation.columns);
    Ok(relation)
}

fn resolve_null_columns(columns: &mut [Column]) {
    for column in columns.iter_mut().filter(|column| column.kind == 0) {
        column.kind = b'L';
    }
}

fn execute_core(
    query: &SelectCore,
    catalog: &QueryTables,
    order_by: &[Order],
    behavior: EngineBehavior,
    variables: Option<&VariableLookup<'_>>,
    budget: &mut Budget,
) -> Result<Relation, String> {
    if let Some(top) = query.top {
        if matches!(top, Top::Rows(count) if !(1..=32_767).contains(&count)) {
            return Err("SQL TOP must be between 1 and 32767".into());
        }
        if order_by.is_empty() {
            return Err("SQL TOP requires ORDER BY".into());
        }
    }

    let mut input = source_rows(&query.from, catalog, budget)?;
    if let Some(predicate) = &query.predicate {
        let predicate = bind_predicate(predicate, &mut |atom| match atom {
            Scalar::Column(column) => bind_column(&input.fields, column, variables, |_| Ok(())),
            _ => Err("SQL WHERE does not permit aggregates".into()),
        })
        .map_err(|error| format!("SQL WHERE: {error}"))?;
        let mut filtered = Vec::new();
        for row in input.rows {
            if predicate.evaluate(Some(&row), &[], budget)? == Some(true) {
                filtered.push(row);
            }
        }
        input.rows = filtered;
    }
    let group_keys = query
        .group_by
        .iter()
        .map(|column| {
            let index = resolve(&input.fields, column)?;
            comparison_type(&input.fields[index].column)?;
            Ok(index)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let group: HashSet<_> = group_keys.iter().copied().collect();
    let mut aggregates = Vec::new();
    let mut projected_sources = HashSet::new();
    let (items, mut columns, aliases) = projections(
        &query.select,
        &input.fields,
        variables,
        !group.is_empty(),
        &mut aggregates,
        &mut projected_sources,
    )?;
    let mut ordered_sources = HashSet::new();
    let order = bind_order(order_by, &input.fields, &columns, &mut |expr| {
        bind_expression(expr, &mut |atom| match atom {
            Scalar::Column(column) => {
                if let Some(index) = output_column(column, &input.fields, &columns) {
                    return Ok(TypedScalar {
                        expr: Rc::clone(&items[index]),
                        column: columns[index].clone(),
                    });
                }
                bind_column(&input.fields, column, variables, |index| {
                    ordered_sources.insert(index);
                    Ok(())
                })
            }
            Scalar::Aggregate(expr) => bind_aggregate(
                expr,
                &input.fields,
                variables,
                &mut aggregates,
                !group.is_empty(),
            ),
            _ => unreachable!("scalar atom"),
        })
    })?;
    let grouped = !group.is_empty() || !aggregates.is_empty();
    if grouped && behavior != EngineBehavior::V70 {
        for index in projected_sources.into_iter().chain(ordered_sources) {
            require_grouped(&input.fields, &group, index)?;
        }
    }

    let having = query
        .having
        .as_ref()
        .map(|predicate| {
            if group.is_empty() && grouped {
                return Err("SQL HAVING with an aggregate requires GROUP BY".into());
            }
            bind_predicate(predicate, &mut |atom| match atom {
                Scalar::Aggregate(expr) => {
                    if group.is_empty() {
                        return Err("SQL HAVING with an aggregate requires GROUP BY".into());
                    }
                    bind_aggregate(expr, &input.fields, variables, &mut aggregates, true)
                }
                Scalar::Column(column) => {
                    if column.table.is_none()
                        && let Some(&index) = aliases.get(column.name.as_str())
                    {
                        return Ok(TypedScalar {
                            expr: Rc::clone(&items[index]),
                            column: columns[index].clone(),
                        });
                    }
                    bind_column(&input.fields, column, variables, |index| {
                        if grouped && behavior != EngineBehavior::V70 {
                            require_grouped(&input.fields, &group, index)?;
                        }
                        Ok(())
                    })
                }
                _ => unreachable!("scalar atom"),
            })
        })
        .transpose()?;

    let mut result = if grouped {
        let width = (items.len() + order.len()).max(group_keys.len() + aggregates.len());
        let groups = if input.rows.is_empty() && behavior != EngineBehavior::V90 {
            Vec::new()
        } else {
            aggregate(&input.rows, &aggregates, width, &group_keys, budget)?
        };
        select_rows(
            groups.into_iter().map(|group| {
                (
                    group.first.map(|i| input.rows[i].as_slice()),
                    group.aggregates,
                )
            }),
            &items,
            &order,
            having.as_ref(),
            budget,
        )?
    } else {
        select_rows(
            input
                .rows
                .iter()
                .map(|row| (Some(row.as_slice()), Vec::new())),
            &items,
            &order,
            having.as_ref(),
            budget,
        )?
    };

    if query.distinct {
        let keep = distinct_mask(
            result.iter().map(|row| row.values.iter().map(Cow::as_ref)),
            budget,
        )?;
        retain_mask(&mut result, keep);
    }
    if !order.is_empty() {
        budget.sort(
            result.iter().map(|row| row.keys.as_slice()),
            result.len(),
            order.len(),
        )?;
        result.sort_by(|left, right| compare_keys(&left.keys, &right.keys, &order));
    }
    let top = match query.top {
        Some(Top::Rows(count)) => count,
        Some(Top::Percent(hundredths)) => (result.len() * hundredths).div_ceil(10_000),
        None => result.len(),
    };
    if result.len() > top {
        let end = if behavior == EngineBehavior::V90 {
            top
        } else {
            top + result[top..]
                .iter()
                .take_while(|row| compare_keys(&result[top - 1].keys, &row.keys, &order).is_eq())
                .count()
        };
        result.truncate(end);
    }

    check_result_text(
        result
            .iter()
            .flat_map(|row| row.values.iter().map(Cow::as_ref)),
    )?;
    let rows = result
        .into_iter()
        .map(|row| {
            row.values
                .into_iter()
                .zip(&mut columns)
                .map(|(value, column)| {
                    if column.kind != b'T'
                        && let Value::Text(bytes) = value.as_ref()
                    {
                        column.width = column.width.max(bytes.len());
                    }
                    value.into_owned()
                })
                .collect()
        })
        .collect();
    Ok(Relation { columns, rows })
}

fn distinct_mask<'a>(
    rows: impl Iterator<Item = impl Iterator<Item = &'a Value>>,
    budget: &mut Budget,
) -> Result<Vec<bool>, String> {
    let mut seen = HashSet::new();
    rows.map(|row| {
        let key = row
            .map(|value| Key::read(value, budget))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(seen.insert(key))
    })
    .collect()
}

fn retain_mask<T>(rows: &mut Vec<T>, mask: Vec<bool>) {
    let mut mask = mask.into_iter();
    rows.retain(|_| mask.next().unwrap());
}

fn check_result_text<'a>(values: impl Iterator<Item = &'a Value>) -> Result<(), String> {
    let mut remaining = MAX_RESULT_TEXT;
    for value in values {
        if let Value::Text(bytes) = value {
            remaining = remaining
                .checked_sub(bytes.len())
                .ok_or("SQL result text limit exceeded")?;
        }
    }
    Ok(())
}

struct Budget(usize);

impl Budget {
    fn spend(&mut self, units: usize) -> Result<(), String> {
        self.0 = self.0.checked_sub(units).ok_or("SQL work limit exceeded")?;
        Ok(())
    }

    fn sort<'a>(
        &mut self,
        keys: impl Iterator<Item = &'a [SortKey<'a>]>,
        row_count: usize,
        key_count: usize,
    ) -> Result<(), String> {
        if row_count < 2 {
            return Ok(());
        }
        let mut widths = vec![1; key_count];
        for row in keys {
            for (width, key) in widths.iter_mut().zip(row) {
                if let Key::Text(text) = key {
                    *width = (*width).max(text.len() + 1);
                }
            }
        }
        let cost = widths
            .into_iter()
            .sum::<usize>()
            .saturating_mul(row_count)
            .saturating_mul(1 + row_count.ilog2() as usize);
        self.spend(cost)
    }
}

fn check_shape(rows: usize, columns: usize) -> Result<(), String> {
    if columns > MAX_COLUMNS {
        return Err("SQL column limit exceeded".into());
    }
    if rows > MAX_ROWS || rows.saturating_mul(columns) > MAX_CELLS {
        return Err("SQL row or cell limit exceeded".into());
    }
    Ok(())
}

struct Field<'a> {
    table: &'a str,
    column: Column,
}

type Row<'a> = Vec<&'a Value>;

struct Input<'a> {
    fields: Vec<Field<'a>>,
    rows: Vec<Row<'a>>,
}

fn resolve(fields: &[Field<'_>], column: &ColumnRef) -> Result<usize, String> {
    resolve_index(fields, column)?.ok_or_else(|| unknown_column(column))
}

fn resolve_index(fields: &[Field<'_>], column: &ColumnRef) -> Result<Option<usize>, String> {
    let mut matches = fields.iter().enumerate().filter(|(_, field)| {
        field.column.name == column.name
            && column
                .table
                .as_deref()
                .is_none_or(|table| table == field.table)
    });
    let first = matches.next();
    if matches.next().is_some() {
        return Err(format!("ambiguous SQL column {}", column.name));
    }
    Ok(first.map(|(i, _)| i))
}

fn unknown_column(column: &ColumnRef) -> String {
    let name = match &column.table {
        Some(table) => format!("{table}.{}", column.name),
        None => column.name.clone(),
    };
    format!("unknown SQL column {name}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComparisonType {
    Text,
    Number,
    Logical,
    Date,
    DateTime,
}

fn comparison_type(column: &Column) -> Result<ComparisonType, String> {
    match column.kind {
        b'C' | b'V' => Ok(ComparisonType::Text),
        b'F' | b'I' | b'N' | b'Y' => Ok(ComparisonType::Number),
        b'L' => Ok(ComparisonType::Logical),
        b'D' => Ok(ComparisonType::Date),
        b'T' => Ok(ComparisonType::DateTime),
        _ => Err(format!("unsupported SQL comparison for {}", column.name)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key<Text> {
    Null,
    Text(Text),
    Number(i128),
    Logical(bool),
    Date([u8; 8]),
}

impl<'a> Key<&'a [u8]> {
    fn read(value: &'a Value, budget: &mut Budget) -> Result<Self, String> {
        let size = match value {
            Value::Text(bytes) => bytes.len() + 1,
            _ => 1,
        };
        budget.spend(size)?;
        Ok(match value {
            Value::Null => Self::Null,
            Value::Text(bytes) => Self::Text(trim_padding(bytes)),
            Value::Number(value) => Self::Number(*value),
            Value::Currency(value) => Self::Number(i128::from(*value)),
            Value::Logical(value) => Self::Logical(*value),
            Value::Date(value) => Self::Date(*value),
        })
    }
}

type Expr<'a> = Rc<BoundScalar<'a>>;
type BoundPredicate<'a> = Predicate<Expr<'a>>;

enum BoundScalar<'a> {
    Column(usize),
    Literal(Cow<'a, Value>),
    Aggregate(usize, AggregateFunction, u8),
    Function(Function, Vec<Expr<'a>>, u8),
    Cast(Expr<'a>, Cast),
    Predicate(BoundPredicate<'a>),
}

struct TypedScalar<'a> {
    expr: Expr<'a>,
    column: Column,
}

fn definition(name: &str, kind: u8, width: usize, scale: u8, nullable: bool) -> Column {
    Column {
        name: name.into(),
        kind,
        width,
        scale,
        nullable,
    }
}

impl<'a> TypedScalar<'a> {
    fn new(expr: BoundScalar<'a>, column: Column) -> Self {
        Self {
            expr: Rc::new(expr),
            column,
        }
    }
}

fn optional_type(column: &Column) -> Result<Option<ComparisonType>, String> {
    (column.kind != 0)
        .then(|| comparison_type(column))
        .transpose()
}

fn merge_types(left: &Column, right: &Column) -> Result<Column, String> {
    let mut output = left.clone();
    if left.kind == 0 {
        output.kind = right.kind;
        output.width = right.width;
        output.scale = right.scale;
    } else if right.kind != 0 {
        let kind = comparison_type(left)?;
        if kind != comparison_type(right)? {
            return Err("matching field types required".into());
        }
        output.width = left.width.max(right.width);
        output.scale = left.scale.max(right.scale);
        if left.kind != right.kind {
            match kind {
                ComparisonType::Number
                    if matches!((left.kind, right.kind), (b'I', b'Y') | (b'Y', b'I')) =>
                {
                    output.kind = b'Y';
                    output.width = 8;
                }
                ComparisonType::Number => {
                    output.kind = b'N';
                    output.width = output.width.max(20);
                }
                ComparisonType::Text => output.kind = b'V',
                _ => {}
            }
        }
        if matches!(output.kind, b'N' | b'F') {
            let whole_width = [left, right]
                .into_iter()
                .map(|column| match column.kind {
                    b'I' => 11,
                    b'Y' => 16,
                    _ => column
                        .width
                        .saturating_sub(usize::from(column.scale) + usize::from(column.scale > 0)),
                })
                .max()
                .unwrap();
            output.width = output
                .width
                .max(whole_width + usize::from(output.scale) + usize::from(output.scale > 0));
        }
    }
    output.nullable |= right.nullable;
    Ok(output)
}

fn normalize_number(value: &mut Value, kind: u8) -> Result<(), String> {
    match (&*value, kind) {
        (Value::Currency(units), b'N' | b'F') => *value = Value::Number(i128::from(*units)),
        (Value::Number(units), b'Y') => {
            *value = Value::Currency(i64::try_from(*units).map_err(|_| "SQL Currency overflow")?);
        }
        _ => {}
    }
    Ok(())
}

fn source_column<'a>(fields: &[Field<'_>], index: usize) -> TypedScalar<'a> {
    TypedScalar::new(BoundScalar::Column(index), fields[index].column.clone())
}

fn bind_column<'a>(
    fields: &[Field<'_>],
    column: &ColumnRef,
    variables: Option<&VariableLookup<'_>>,
    source: impl FnOnce(usize) -> Result<(), String>,
) -> Result<TypedScalar<'a>, String> {
    let explicit_memory = variables.is_some() && column.table.as_deref() == Some("M");
    if !explicit_memory && let Some(index) = resolve_index(fields, column)? {
        source(index)?;
        return Ok(source_column(fields, index));
    }
    if (explicit_memory || column.table.is_none())
        && let Some(value) = variables.and_then(|lookup| lookup(&column.name))
        && let Some(literal) = bind_memory_variable(&column.name, value)?
    {
        return Ok(literal);
    }
    Err(unknown_column(column))
}

fn bind_memory_variable<'a>(
    name: &str,
    value: ArrayValue,
) -> Result<Option<TypedScalar<'a>>, String> {
    let value = match value {
        ArrayValue::Character(text) => Value::Text(
            encode_windows_1252(&text)
                .ok_or_else(|| format!("SQL memory variable {name} requires Windows-1252"))?,
        ),
        ArrayValue::Number(number) => {
            let units = (number * DECIMAL_UNIT as f64).round();
            if !(i128::MIN as f64..-(i128::MIN as f64)).contains(&units) {
                return Err(format!(
                    "SQL memory variable {name} is out of numeric range"
                ));
            }
            Value::Number(units as i128)
        }
        ArrayValue::Currency(units) => Value::Currency(units),
        ArrayValue::Logical(flag) => Value::Logical(flag),
        ArrayValue::Date(bytes) => Value::Date(bytes),
        ArrayValue::DateTime(bytes) => {
            let mut text = bytes.to_vec();
            text.extend_from_slice(if bytes == [b' '; 14] { b"   " } else { b"000" });
            return Ok(Some(TypedScalar::new(
                BoundScalar::Literal(Cow::Owned(Value::Text(text))),
                definition(name, b'T', 8, 0, false),
            )));
        }
        ArrayValue::Null => Value::Null,
        _ => return Ok(None),
    };
    let mut column = literal_column(&value);
    column.name = name.into();
    Ok(Some(TypedScalar::new(
        BoundScalar::Literal(Cow::Owned(value)),
        column,
    )))
}

fn literal_column(value: &Value) -> Column {
    let (kind, width, scale) = match value {
        Value::Null => (0, 1, 0),
        Value::Text(bytes) => (b'C', bytes.len().max(1), 0),
        Value::Number(units) => (b'N', 20, if units % DECIMAL_UNIT == 0 { 0 } else { 4 }),
        Value::Currency(_) => (b'Y', 8, 4),
        Value::Logical(_) => (b'L', 1, 0),
        Value::Date(_) => (b'D', 8, 0),
    };
    definition("EXP", kind, width, scale, kind == 0)
}

fn bind_expression<'a>(
    expression: &'a Scalar,
    bind: &mut impl FnMut(&'a Scalar) -> Result<TypedScalar<'a>, String>,
) -> Result<TypedScalar<'a>, String> {
    Ok(match expression {
        Scalar::Column(_) | Scalar::Aggregate(_) => bind(expression)?,
        Scalar::Literal(value) => TypedScalar::new(
            BoundScalar::Literal(Cow::Borrowed(value)),
            literal_column(value),
        ),
        Scalar::Cast(value, target) => {
            let value = bind_expression(value, bind)?;
            TypedScalar::new(
                BoundScalar::Cast(value.expr, *target),
                definition(
                    "CAST",
                    target.kind,
                    usize::from(target.width),
                    target.scale,
                    value.column.nullable,
                ),
            )
        }
        Scalar::Predicate(predicate) => {
            let predicate = bind_predicate(predicate, bind)?;
            let nullable = !matches!(predicate, Predicate::IsNull(_));
            TypedScalar::new(
                BoundScalar::Predicate(predicate),
                definition("EXP", b'L', 1, 0, nullable),
            )
        }
        Scalar::Function(function, args) => {
            let args = args
                .iter()
                .map(|arg| bind_expression(arg, bind))
                .collect::<Result<Vec<_>, _>>()?;
            let column = function_definition(*function, &args)?;
            TypedScalar::new(
                BoundScalar::Function(
                    *function,
                    args.into_iter().map(|arg| arg.expr).collect(),
                    column.kind,
                ),
                column,
            )
        }
    })
}

pub(super) fn scalar_function(name: &str) -> Option<(Function, usize, usize)> {
    const SIGNATURES: &[(&str, usize, usize)] = &[
        ("ALLTRIM", 1, 25),
        ("UPPER", 1, 1),
        ("LOWER", 1, 1),
        ("LEFT", 2, 2),
        ("RIGHT", 2, 2),
        ("SUBSTR", 2, 3),
        ("LEFTC", 2, 2),
        ("RIGHTC", 2, 2),
        ("SUBSTRC", 2, 3),
        ("LENC", 1, 1),
        ("AT_C", 2, 3),
        ("PADR", 2, 3),
        ("PADL", 2, 3),
        ("PADC", 2, 3),
        ("STR", 1, 3),
        ("VAL", 1, 1),
        ("TRANSFORM", 1, 2),
        ("DTOC", 1, 2),
        ("DTOS", 1, 1),
        ("YEAR", 1, 1),
        ("MONTH", 1, 1),
        ("DAY", 1, 1),
        ("ABS", 1, 1),
        ("ROUND", 2, 2),
        ("INT", 1, 1),
        ("IIF", 3, 3),
    ];
    SIGNATURES
        .iter()
        .find(|&&(builtin, _, _)| builtin == name)
        .map(|&(builtin, min, max)| (Function::String(builtin), min, max))
}

fn function_definition(function: Function, args: &[TypedScalar<'_>]) -> Result<Column, String> {
    let mut column = match function {
        Function::Nvl => {
            let mut column = merge_types(&args[0].column, &args[1].column)?;
            column.nullable = args[0].column.nullable && args[1].column.nullable;
            column
        }
        Function::Icase => {
            let (pairs, default) = args.as_chunks::<2>();
            let mut column = default
                .first()
                .map_or_else(|| literal_column(&Value::Null), |arg| arg.column.clone());
            for [test, result] in pairs {
                expect_type(
                    &test.column,
                    ComparisonType::Logical,
                    "SQL ICASE requires a logical condition",
                )?;
                column = merge_types(&column, &result.column)?;
            }
            column
        }
        Function::Empty => definition("EMPTY", b'L', 1, 0, false),
        Function::String(name) => return scalar_definition(name, args),
    };
    column.name = match function {
        Function::Nvl => "NVL",
        Function::Icase => "ICASE",
        _ => return Ok(column),
    }
    .into();
    Ok(column)
}

fn scalar_definition(name: &str, args: &[TypedScalar<'_>]) -> Result<Column, String> {
    use ComparisonType::{Date, Logical, Number, Text};

    let (_, min, max) =
        scalar_function(name).ok_or_else(|| format!("unsupported SQL function {name}"))?;
    if !(min..=max).contains(&args.len()) {
        return Err(format!("invalid number of SQL {name} arguments"));
    }
    let check = |index: usize, kind: ComparisonType| {
        args.get(index).map_or(Ok(()), |arg| {
            expect_type(
                &arg.column,
                kind,
                &format!("SQL {name} argument {} requires {kind:?}", index + 1),
            )
        })
    };
    let input = &args[0].column;
    let mut nullable = args.iter().any(|arg| arg.column.nullable);
    let (kind, width, scale) = match name {
        "IIF" => {
            check(0, Logical)?;
            let mut column = merge_types(&args[1].column, &args[2].column)?;
            column.name = name.into();
            return Ok(column);
        }
        "ALLTRIM" | "UPPER" | "LOWER" | "LEFT" | "RIGHT" | "SUBSTR" | "LEFTC" | "RIGHTC"
        | "SUBSTRC" => {
            check(0, Text)?;
            if !matches!(name, "ALLTRIM") {
                check(1, Number)?;
                check(2, Number)?;
            }
            (b'C', input.width, 0)
        }
        "LENC" | "AT_C" | "VAL" => {
            check(0, Text)?;
            if name == "AT_C" {
                check(1, Text)?;
                check(2, Number)?;
            }
            (b'N', 20, if name == "VAL" { 4 } else { 0 })
        }
        "PADR" | "PADL" | "PADC" => {
            if optional_type(input)? == Some(Logical) {
                return Err(format!(
                    "SQL {name} requires a character, numeric or date value"
                ));
            }
            check(1, Number)?;
            check(2, Text)?;
            (b'C', literal_width(&args[1], 0, usize::MAX).unwrap_or(1), 0)
        }
        "STR" => {
            check(0, Number)?;
            check(1, Number)?;
            check(2, Number)?;
            let width = args
                .get(1)
                .map_or(10, |arg| literal_width(arg, 1, 237).unwrap_or(1));
            (b'C', width, 0)
        }
        "TRANSFORM" => {
            optional_type(input)?;
            check(1, Text)?;
            (b'C', 1, 0)
        }
        "DTOC" | "DTOS" | "YEAR" | "MONTH" | "DAY" => {
            check(0, Date)?;
            nullable = input.nullable;
            if matches!(name, "DTOC" | "DTOS") {
                (b'C', 8, 0)
            } else {
                (b'N', 4, 0)
            }
        }
        "ABS" | "ROUND" | "INT" => {
            check(0, Number)?;
            check(1, Number)?;
            (b'N', 20, if name == "INT" { 0 } else { input.scale.min(4) })
        }
        _ => unreachable!("SQL scalar function"),
    };
    Ok(definition(name, kind, width, scale, nullable))
}

fn literal_width(arg: &TypedScalar<'_>, min: usize, max: usize) -> Option<usize> {
    let BoundScalar::Literal(value) = arg.expr.as_ref() else {
        return None;
    };
    let Value::Number(units) = value.as_ref() else {
        return None;
    };
    let width = (*units / DECIMAL_UNIT).clamp(min as i128, max as i128) as usize;
    Some(width.max(1))
}

fn expect_type(column: &Column, expected: ComparisonType, error: &str) -> Result<(), String> {
    if optional_type(column)?.is_some_and(|kind| kind != expected) {
        return Err(error.into());
    }
    Ok(())
}

fn match_types(left: &Column, right: &Column) -> Result<(), String> {
    if let (Some(left), Some(right)) = (optional_type(left)?, optional_type(right)?)
        && left != right
    {
        return Err("SQL comparison requires matching field types".into());
    }
    Ok(())
}

fn bind_predicate<'a>(
    predicate: &'a Predicate<Scalar>,
    bind: &mut impl FnMut(&'a Scalar) -> Result<TypedScalar<'a>, String>,
) -> Result<BoundPredicate<'a>, String> {
    Ok(match predicate {
        Predicate::And(terms) | Predicate::Or(terms) => {
            let terms = terms
                .iter()
                .map(|term| bind_predicate(term, bind))
                .collect::<Result<_, _>>()?;
            if matches!(predicate, Predicate::And(_)) {
                Predicate::And(terms)
            } else {
                Predicate::Or(terms)
            }
        }
        Predicate::Not(term) => Predicate::Not(Box::new(bind_predicate(term, bind)?)),
        Predicate::Logical(value) => {
            let value = bind_expression(value, bind)?;
            expect_type(
                &value.column,
                ComparisonType::Logical,
                "SQL predicate requires a logical expression",
            )?;
            Predicate::Logical(value.expr)
        }
        Predicate::Compare(op, left, right) => {
            let left = bind_expression(left, bind)?;
            let right = bind_expression(right, bind)?;
            match_types(&left.column, &right.column)?;
            Predicate::Compare(*op, left.expr, right.expr)
        }
        Predicate::IsNull(value) => Predicate::IsNull(bind_expression(value, bind)?.expr),
        Predicate::Like(left, right) => {
            let left = bind_expression(left, bind)?;
            let right = bind_expression(right, bind)?;
            for operand in [&left, &right] {
                expect_type(
                    &operand.column,
                    ComparisonType::Text,
                    "SQL LIKE requires character operands",
                )?;
            }
            Predicate::Like(left.expr, right.expr)
        }
        Predicate::Between(value, lower, upper) => {
            let value = bind_expression(value, bind)?;
            let lower = bind_expression(lower, bind)?;
            let upper = bind_expression(upper, bind)?;
            match_types(&value.column, &lower.column)?;
            match_types(&value.column, &upper.column)?;
            Predicate::Between(value.expr, lower.expr, upper.expr)
        }
        Predicate::In(value, list) => {
            let value = bind_expression(value, bind)?;
            let options = list
                .iter()
                .map(|item| {
                    let item = bind_expression(item, bind)?;
                    match_types(&value.column, &item.column)?;
                    Ok(item.expr)
                })
                .collect::<Result<_, String>>()?;
            Predicate::In(value.expr, options)
        }
    })
}

impl BoundScalar<'_> {
    fn read<'row>(
        &'row self,
        row: Option<&[&'row Value]>,
        aggregates: &[AggregateValue<'row>],
        budget: &mut Budget,
    ) -> Result<Cow<'row, Value>, String> {
        budget.spend(1)?;
        Ok(match self {
            Self::Column(index) => {
                Cow::Borrowed(row.ok_or("SQL column has no source row")?[*index])
            }
            Self::Literal(value) => Cow::Borrowed(value.as_ref()),
            Self::Aggregate(index, function, kind) => {
                aggregates[*index].read(*function, *kind, budget)?
            }
            Self::Cast(value, target) => {
                let value = value.read(row, aggregates, budget)?;
                Cow::Owned(cast_value(value.as_ref(), *target, budget)?)
            }
            Self::Predicate(predicate) => Cow::Owned(
                predicate
                    .evaluate(row, aggregates, budget)?
                    .map_or(Value::Null, Value::Logical),
            ),
            Self::Function(function, args, kind) => {
                eval_function(*function, *kind, args, row, aggregates, budget)?
            }
        })
    }
}

fn eval_function<'row>(
    function: Function,
    kind: u8,
    args: &'row [Expr<'_>],
    row: Option<&[&'row Value]>,
    aggregates: &[AggregateValue<'row>],
    budget: &mut Budget,
) -> Result<Cow<'row, Value>, String> {
    let value = match function {
        Function::Nvl => {
            let first = args[0].read(row, aggregates, budget)?;
            if matches!(first.as_ref(), Value::Null) {
                args[1].read(row, aggregates, budget)?
            } else {
                first
            }
        }
        Function::Icase => {
            let (pairs, default) = args.as_chunks::<2>();
            let mut selected = default.first();
            for [test, value] in pairs {
                let test = test.read(row, aggregates, budget)?;
                if matches!(test.as_ref(), Value::Logical(true)) {
                    selected = Some(value);
                    break;
                }
            }
            match selected {
                Some(value) => value.read(row, aggregates, budget)?,
                None => Cow::Borrowed(&Value::Null),
            }
        }
        Function::String("IIF") => {
            let test = args[0].read(row, aggregates, budget)?;
            let branch = if matches!(test.as_ref(), Value::Logical(true)) {
                &args[1]
            } else {
                &args[2]
            };
            branch.read(row, aggregates, budget)?
        }
        Function::Empty => {
            let value = args[0].read(row, aggregates, budget)?;
            let empty = match value.as_ref() {
                Value::Text(bytes) => {
                    budget.spend(bytes.len())?;
                    bytes
                        .iter()
                        .all(|byte| matches!(*byte, b' ' | b'\t' | b'\r' | b'\n'))
                }
                Value::Number(value) => *value == 0,
                Value::Currency(value) => *value == 0,
                Value::Date(date) => date == b"        ",
                Value::Logical(value) => !value,
                Value::Null => false,
            };
            Cow::Owned(Value::Logical(empty))
        }
        Function::String(name) => {
            let args = args
                .iter()
                .map(|arg| arg.read(row, aggregates, budget))
                .collect::<Result<Vec<_>, String>>()?;
            Cow::Owned(eval_scalar_function(name, &args, budget)?)
        }
    };
    if matches!(
        (value.as_ref(), kind),
        (Value::Currency(_), b'N' | b'F') | (Value::Number(_), b'Y')
    ) {
        let mut value = value.into_owned();
        normalize_number(&mut value, kind)?;
        return Ok(Cow::Owned(value));
    }
    Ok(value)
}

fn eval_scalar_function(
    name: &str,
    args: &[Cow<'_, Value>],
    budget: &mut Budget,
) -> Result<Value, String> {
    match name {
        "ABS" | "ROUND" | "INT" => eval_numeric_function(name, args),
        "DTOC" | "DTOS" | "YEAR" | "MONTH" | "DAY" => eval_date_function(name, args, budget),
        _ => eval_string_function(name, args, budget),
    }
}

fn eval_numeric_function(name: &str, args: &[Cow<'_, Value>]) -> Result<Value, String> {
    if args.iter().any(|arg| matches!(arg.as_ref(), Value::Null)) {
        return Ok(Value::Null);
    }
    let units = cast_number(&args[0])?;
    let units = match name {
        "ABS" => units.checked_abs().ok_or("SQL ABS overflow")?,
        "INT" => units / DECIMAL_UNIT * DECIMAL_UNIT,
        "ROUND" => {
            let places = cast_number(&args[1])? / DECIMAL_UNIT;
            if places >= 4 {
                return Ok(Value::Number(units));
            }
            let Some(factor) = u32::try_from(4 - places)
                .ok()
                .and_then(|power| 10_i128.checked_pow(power))
            else {
                return Ok(Value::Number(0));
            };
            round_scaled(units, factor)?
                .checked_mul(factor)
                .ok_or("SQL ROUND overflow")?
        }
        _ => unreachable!("SQL numeric function"),
    };
    Ok(Value::Number(units))
}

fn eval_date_function(
    name: &str,
    args: &[Cow<'_, Value>],
    budget: &mut Budget,
) -> Result<Value, String> {
    use math_date::MathDateValue;

    let date = match args[0].as_ref() {
        Value::Null => return Ok(Value::Null),
        Value::Date(date) => math_date::VfpDate::from_prg_bytes(*date)
            .ok_or_else(|| format!("SQL {name} requires a valid date"))?,
        _ => unreachable!("bound SQL date argument"),
    };
    // The presence of DTOC's optional argument selects the index format.
    let operands = [MathDateValue::Date(date), MathDateValue::Null];
    let result = math_date::eval_math_date_function(
        name,
        &operands[..args.len()],
        &mut math_date::MathDateContext::default(),
    )
    .map_err(|error| format!("SQL {name}: {error}"))?;
    match result {
        MathDateValue::Number(number) => Ok(Value::Number(number as i128 * DECIMAL_UNIT)),
        MathDateValue::Character(text) => text_result(&text, budget),
        _ => unreachable!("SQL date function result"),
    }
}

fn eval_string_function(
    name: &str,
    args: &[Cow<'_, Value>],
    budget: &mut Budget,
) -> Result<Value, String> {
    use strings::StdVal;

    // In the SQL engine's Windows-1252 projection, each encoded character is one byte.
    let name = match name {
        "LEFTC" => "LEFT",
        "RIGHTC" => "RIGHT",
        "SUBSTRC" => "SUBSTR",
        "AT_C" => "AT",
        _ => name,
    };
    let args = args
        .iter()
        .map(|arg| {
            Ok(match arg.as_ref() {
                Value::Text(bytes) => {
                    budget.spend(bytes.len())?;
                    StdVal::Character(decode_windows_1252(bytes))
                }
                Value::Number(n) => StdVal::Number(*n as f64 / DECIMAL_UNIT as f64),
                Value::Currency(n) => StdVal::Currency(*n),
                Value::Logical(flag) => StdVal::Logical(*flag),
                Value::Date(date) => StdVal::Date(*date),
                Value::Null => StdVal::Null,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    match strings::eval_string_function(name, &args).expect("SQL string function")? {
        StdVal::Character(text) => text_result(&text, budget),
        StdVal::Number(number) => {
            let units = (number * DECIMAL_UNIT as f64).round();
            if !(i128::MIN as f64..-(i128::MIN as f64)).contains(&units) {
                return Err("SQL numeric function result is out of range".into());
            }
            Ok(Value::Number(units as i128))
        }
        StdVal::Currency(units) => Ok(Value::Currency(units)),
        StdVal::Null => Ok(Value::Null),
        _ => unreachable!("SQL string function result"),
    }
}

fn text_result(text: &str, budget: &mut Budget) -> Result<Value, String> {
    budget.spend(text.len())?;
    let bytes = encode_windows_1252(text).ok_or("SQL string result requires Windows-1252")?;
    Ok(Value::Text(bytes))
}

impl BoundPredicate<'_> {
    fn evaluate<'row>(
        &self,
        row: Option<&[&'row Value]>,
        aggregates: &[AggregateValue<'row>],
        budget: &mut Budget,
    ) -> Result<Option<bool>, String> {
        budget.spend(1)?;
        match self {
            Self::And(terms) => Self::evaluate_terms(terms, false, row, aggregates, budget),
            Self::Or(terms) => Self::evaluate_terms(terms, true, row, aggregates, budget),
            Self::Not(term) => Ok(term.evaluate(row, aggregates, budget)?.map(|value| !value)),
            Self::Logical(value) => match value.read(row, aggregates, budget)?.as_ref() {
                Value::Logical(value) => Ok(Some(*value)),
                Value::Null => Ok(None),
                _ => Err("SQL predicate requires a logical expression".into()),
            },
            Self::IsNull(value) => Ok(Some(matches!(
                value.read(row, aggregates, budget)?.as_ref(),
                Value::Null
            ))),
            Self::Compare(op, left, right) => {
                let left = left.read(row, aggregates, budget)?;
                let right = right.read(row, aggregates, budget)?;
                Ok(
                    compare_values(&left, &right, budget)?.map(|order| match op {
                        Comparison::Equal => order.is_eq(),
                        Comparison::NotEqual => order.is_ne(),
                        Comparison::Less => order.is_lt(),
                        Comparison::LessEqual => order.is_le(),
                        Comparison::Greater => order.is_gt(),
                        Comparison::GreaterEqual => order.is_ge(),
                    }),
                )
            }
            Self::Like(left, right) => {
                let left = left.read(row, aggregates, budget)?;
                let right = right.read(row, aggregates, budget)?;
                match (left.as_ref(), right.as_ref()) {
                    (Value::Text(text), Value::Text(pattern)) => {
                        let text = trim_padding(text);
                        let pattern = trim_padding(pattern);
                        let attempts = if pattern
                            .strip_suffix(b"%")
                            .unwrap_or(pattern)
                            .contains(&b'%')
                        {
                            text.len() + 1
                        } else {
                            1
                        };
                        budget.spend((pattern.len() + text.len() + 1).saturating_mul(attempts))?;
                        Ok(Some(xml_cursor::sql_like(
                            &decode_windows_1252(text),
                            &decode_windows_1252(pattern),
                            false,
                        )))
                    }
                    (Value::Null, _) | (_, Value::Null) => Ok(None),
                    _ => Err("SQL LIKE requires character operands".into()),
                }
            }
            Self::Between(value, lower, upper) => {
                let value = value.read(row, aggregates, budget)?;
                let lower = lower.read(row, aggregates, budget)?;
                let lower = compare_values(&value, &lower, budget)?.map(Ordering::is_ge);
                if lower == Some(false) {
                    return Ok(lower);
                }
                let upper = upper.read(row, aggregates, budget)?;
                let upper = compare_values(&value, &upper, budget)?.map(Ordering::is_le);
                Ok(if upper == Some(false) {
                    upper
                } else {
                    lower.zip(upper).map(|(a, b)| a && b)
                })
            }
            Self::In(value, list) => {
                let value = value.read(row, aggregates, budget)?;
                let mut unknown = matches!(value.as_ref(), Value::Null);
                for item in list {
                    let item = item.read(row, aggregates, budget)?;
                    match compare_values(&value, &item, budget)? {
                        Some(Ordering::Equal) => return Ok(Some(true)),
                        None => unknown = true,
                        _ => {}
                    }
                }
                Ok((!unknown).then_some(false))
            }
        }
    }

    fn evaluate_terms<'row>(
        terms: &[Self],
        decisive: bool,
        row: Option<&[&'row Value]>,
        aggregates: &[AggregateValue<'row>],
        budget: &mut Budget,
    ) -> Result<Option<bool>, String> {
        let mut unknown = false;
        for term in terms {
            let value = term.evaluate(row, aggregates, budget)?;
            if value == Some(decisive) {
                return Ok(value);
            }
            unknown |= value.is_none();
        }
        Ok(if unknown { None } else { Some(!decisive) })
    }
}

fn compare_values(
    left: &Value,
    right: &Value,
    budget: &mut Budget,
) -> Result<Option<Ordering>, String> {
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(None);
    }
    Ok(Some(
        Key::read(left, budget)?.cmp(&Key::read(right, budget)?),
    ))
}

fn trim_padding(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes
        .iter()
        .rposition(|&byte| byte != b' ')
        .map_or(0, |last| last + 1)]
}

fn cast_value(value: &Value, target: Cast, budget: &mut Budget) -> Result<Value, String> {
    use filesys::{CastType, Value as ScalarValue};
    if matches!(value, Value::Null) {
        return Ok(Value::Null);
    }
    if let Value::Text(bytes) = value {
        budget.spend(bytes.len())?;
    }
    match target.kind {
        b'C' | b'V' => {
            let width = usize::from(target.width);
            budget.spend(width)?;
            let mut bytes = match value {
                Value::Text(bytes) => bytes[..bytes.len().min(width)].to_vec(),
                Value::Number(units) => {
                    let text = super::format_number(*units, 4);
                    text.trim_end_matches('0')
                        .trim_end_matches('.')
                        .as_bytes()
                        .to_vec()
                }
                _ => {
                    let ScalarValue::Character(text) = filesys::cast(
                        &stdlib_value(value),
                        CastType::Character {
                            width: Some(target.width),
                        },
                    )
                    .map_err(|error| format!("SQL CAST: {error}"))?
                    else {
                        unreachable!("character CAST");
                    };
                    let bytes =
                        encode_windows_1252(&text).ok_or("SQL CAST requires Windows-1252")?;
                    trim_padding(&bytes).to_vec()
                }
            };
            bytes.truncate(width);
            if target.kind == b'C' {
                bytes.resize(width, b' ');
            }
            Ok(Value::Text(bytes))
        }
        b'N' | b'I' | b'Y' => {
            let units = cast_number(value)?;
            match target.kind {
                b'Y' => Ok(Value::Currency(
                    i64::try_from(units).map_err(|_| "SQL CAST Currency overflow")?,
                )),
                b'I' => {
                    let whole = round_scaled(units, DECIMAL_UNIT)?;
                    i32::try_from(whole).map_err(|_| "SQL CAST Integer overflow")?;
                    Ok(Value::Number(whole * DECIMAL_UNIT))
                }
                _ => {
                    let factor = 10_i128.pow(u32::from(4_u8.saturating_sub(target.scale)));
                    let rounded = round_scaled(units, factor)?
                        .checked_mul(factor)
                        .ok_or("SQL CAST Numeric overflow")?;
                    if super::format_number(rounded, target.scale).len() > usize::from(target.width)
                    {
                        return Err("SQL CAST Numeric overflow".into());
                    }
                    Ok(Value::Number(rounded))
                }
            }
        }
        b'D' | b'L' => {
            let target = if target.kind == b'D' {
                CastType::Date
            } else {
                CastType::Logical
            };
            match filesys::cast(&stdlib_value(value), target)
                .map_err(|error| format!("SQL CAST: {error}"))?
            {
                ScalarValue::Date(date) => Ok(Value::Date(date.unwrap_or(*b"        "))),
                ScalarValue::Logical(flag) => Ok(Value::Logical(flag)),
                _ => unreachable!("Date or Logical CAST"),
            }
        }
        _ => unreachable!("SQL CAST type"),
    }
}

fn stdlib_value(value: &Value) -> filesys::Value {
    use filesys::Value as ScalarValue;
    match value {
        Value::Text(bytes) => ScalarValue::Character(decode_windows_1252(bytes)),
        Value::Number(units) => ScalarValue::Number(*units as f64 / DECIMAL_UNIT as f64),
        Value::Currency(units) => ScalarValue::Currency(*units),
        Value::Date(date) => ScalarValue::Date((date != b"        ").then_some(*date)),
        Value::Logical(flag) => ScalarValue::Logical(*flag),
        Value::Null => ScalarValue::Null(None),
    }
}

fn cast_number(value: &Value) -> Result<i128, String> {
    match value {
        Value::Number(units) => Ok(*units),
        Value::Currency(units) => Ok(i128::from(*units)),
        Value::Logical(flag) => Ok(i128::from(*flag) * DECIMAL_UNIT),
        Value::Text(bytes) => {
            if let Ok(units) = super::decimal(bytes.trim_ascii()) {
                return Ok(units);
            }
            let filesys::Value::Currency(units) =
                filesys::cast(&stdlib_value(value), filesys::CastType::Currency)
                    .map_err(|error| format!("SQL CAST: {error}"))?
            else {
                unreachable!("Currency CAST");
            };
            Ok(i128::from(units))
        }
        _ => Err("SQL CAST requires a numeric or character value".into()),
    }
}

fn round_scaled(units: i128, factor: i128) -> Result<i128, String> {
    let fraction = units % factor;
    let adjustment = if fraction.abs() >= factor / 2 + factor % 2 {
        units.signum()
    } else {
        0
    };
    (units / factor)
        .checked_add(adjustment)
        .ok_or_else(|| "SQL CAST overflow".into())
}

fn source_rows<'a>(
    source: &'a Source,
    catalog: &'a QueryTables,
    budget: &mut Budget,
) -> Result<Input<'a>, String> {
    match source {
        Source::Table {
            database,
            name,
            alias,
        } => {
            let relation = catalog.lookup(database.as_deref(), name)?;
            check_shape(relation.rows.len(), relation.columns.len())?;
            budget.spend(relation.rows.len() * relation.columns.len())?;
            let table = alias.as_deref().unwrap_or(name);
            Ok(Input {
                fields: relation
                    .columns
                    .iter()
                    .cloned()
                    .map(|column| Field { table, column })
                    .collect(),
                rows: relation
                    .rows
                    .iter()
                    .map(|row| row.iter().collect())
                    .collect(),
            })
        }
        Source::Join {
            kind,
            left,
            right,
            on,
        } => {
            let left = source_rows(left, catalog, budget)?;
            let right = source_rows(right, catalog, budget)?;
            join(left, right, *kind, on, budget)
        }
    }
}

fn join<'a>(
    left: Input<'a>,
    right: Input<'a>,
    kind: JoinKind,
    on: &(ColumnRef, ColumnRef),
    budget: &mut Budget,
) -> Result<Input<'a>, String> {
    let left_width = left.fields.len();
    let right_width = right.fields.len();
    let width = left_width + right_width;
    check_shape(0, width)?;
    let left_names: HashSet<_> = left.fields.iter().map(|field| field.table).collect();
    if let Some(field) = right
        .fields
        .iter()
        .find(|field| left_names.contains(field.table))
    {
        return Err(format!("duplicate SQL table alias {}", field.table));
    }
    let mut fields = left.fields;
    fields.extend(right.fields);
    let mut lhs = resolve(&fields, &on.0)?;
    let mut rhs = resolve(&fields, &on.1)?;
    if lhs >= left_width {
        std::mem::swap(&mut lhs, &mut rhs);
    }
    if lhs >= left_width || rhs < left_width {
        return Err("SQL JOIN must compare a column from each operand".into());
    }
    if comparison_type(&fields[lhs].column)? != comparison_type(&fields[rhs].column)? {
        return Err("incompatible SQL JOIN column types".into());
    }
    rhs -= left_width;

    let keep_left = matches!(kind, JoinKind::Left | JoinKind::Full);
    let keep_right = matches!(kind, JoinKind::Right | JoinKind::Full);
    if keep_left {
        for field in &mut fields[left_width..] {
            field.column.nullable = true;
        }
    }
    if keep_right {
        for field in &mut fields[..left_width] {
            field.column.nullable = true;
        }
    }

    let mut index: HashMap<Key<&[u8]>, Vec<usize>> = HashMap::new();
    for (i, row) in right.rows.iter().enumerate() {
        let key = Key::read(row[rhs], budget)?;
        if key != Key::Null {
            index.entry(key).or_default().push(i);
        }
    }
    let mut right_matched = if keep_right {
        vec![false; right.rows.len()]
    } else {
        Vec::new()
    };
    let mut rows = Vec::new();
    let left_null = vec![&Value::Null; left_width];
    let right_null = vec![&Value::Null; right_width];
    let mut append = |left: &[&'a Value], right: &[&'a Value], budget: &mut Budget| {
        check_shape(rows.len() + 1, width)?;
        budget.spend(width)?;
        rows.push(left.iter().chain(right).copied().collect());
        Ok::<_, String>(())
    };
    for row in &left.rows {
        let key = Key::read(row[lhs], budget)?;
        if let Some(matches) = index.get(&key) {
            for &i in matches {
                append(row, &right.rows[i], budget)?;
                if keep_right {
                    right_matched[i] = true;
                }
            }
        } else if keep_left {
            append(row, &right_null, budget)?;
        }
    }
    for (row, matched) in right.rows.iter().zip(right_matched) {
        if !matched {
            append(&left_null, row, budget)?;
        }
    }

    Ok(Input { fields, rows })
}

struct AggregatePlan<'a> {
    function: AggregateFunction,
    factors: Vec<Expr<'a>>,
}

enum AggregateValue<'a> {
    Count(usize),
    Total { units: i128, count: usize },
    Extreme(Cow<'a, Value>),
}

impl AggregatePlan<'_> {
    fn initial(&self) -> AggregateValue<'_> {
        match self.function {
            AggregateFunction::Count => AggregateValue::Count(0),
            AggregateFunction::Sum | AggregateFunction::Avg => {
                AggregateValue::Total { units: 0, count: 0 }
            }
            AggregateFunction::Min | AggregateFunction::Max => {
                AggregateValue::Extreme(Cow::Borrowed(&Value::Null))
            }
        }
    }

    fn accumulate<'row>(
        &'row self,
        state: &mut AggregateValue<'row>,
        row: &[&'row Value],
        budget: &mut Budget,
    ) -> Result<(), String> {
        budget.spend(1)?;
        let Some((first, factors)) = self.factors.split_first() else {
            let AggregateValue::Count(count) = state else {
                unreachable!("only COUNT(*) has no operand");
            };
            *count += 1;
            return Ok(());
        };
        let mut value = first.read(Some(row), &[], budget)?;
        for factor in factors {
            let next = factor.read(Some(row), &[], budget)?;
            value = Cow::Owned(
                match (aggregate_number(&value)?, aggregate_number(&next)?) {
                    (Some(left), Some(right)) => {
                        Value::Number(multiply(left, right).ok_or("SQL multiplication overflow")?)
                    }
                    _ => Value::Null,
                },
            );
        }
        if matches!(value.as_ref(), Value::Null) {
            return Ok(());
        }
        match state {
            AggregateValue::Count(count) => *count += 1,
            AggregateValue::Total { units, count } => {
                let value = aggregate_number(&value)?.expect("NULL was skipped");
                *units = units
                    .checked_add(value)
                    .ok_or_else(|| format!("SQL {} overflow", self.function.name()))?;
                *count += 1;
            }
            AggregateValue::Extreme(best) => {
                let wanted = if matches!(self.function, AggregateFunction::Min) {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
                if compare_values(&value, best, budget)?.is_none_or(|order| order == wanted) {
                    *best = value;
                }
            }
        }
        Ok(())
    }
}

impl<'a> AggregateValue<'a> {
    fn read(
        &self,
        function: AggregateFunction,
        kind: u8,
        budget: &mut Budget,
    ) -> Result<Cow<'a, Value>, String> {
        let units = match self {
            Self::Count(count) => *count as i128 * DECIMAL_UNIT,
            Self::Total { count: 0, .. } => return Ok(Cow::Borrowed(&Value::Null)),
            Self::Total { units, count } if matches!(function, AggregateFunction::Avg) => {
                round_scaled(*units, *count as i128)?
            }
            Self::Total { units, .. } => *units,
            Self::Extreme(value) => {
                if let (b'Y', Value::Number(units)) = (kind, value.as_ref()) {
                    *units
                } else {
                    if let Cow::Owned(Value::Text(bytes)) = value {
                        budget.spend(bytes.len())?;
                    }
                    return Ok(value.clone());
                }
            }
        };
        Ok(Cow::Owned(if kind == b'Y' {
            let units = i64::try_from(units)
                .map_err(|_| format!("SQL Currency {} overflow", function.name()))?;
            Value::Currency(units)
        } else {
            Value::Number(units)
        }))
    }
}

fn aggregate_number(value: &Value) -> Result<Option<i128>, String> {
    match value {
        Value::Number(units) => Ok(Some(*units)),
        Value::Currency(units) => Ok(Some(i128::from(*units))),
        Value::Null => Ok(None),
        _ => Err("SQL aggregate requires a numeric value".into()),
    }
}

fn multiply(left: i128, right: i128) -> Option<i128> {
    let negative = left.is_negative() != right.is_negative();
    let left = left.unsigned_abs();
    let right = right.unsigned_abs();
    let unit = DECIMAL_UNIT as u128;
    let left_fraction = left % unit;
    let right_fraction = right % unit;
    // Split the product before scaling so the unscaled intermediate need not fit.
    let magnitude = (left / unit)
        .checked_mul(right)?
        .checked_add(left_fraction * (right / unit))?
        .checked_add((left_fraction * right_fraction + unit / 2) / unit)?;
    if negative && magnitude == i128::MIN.unsigned_abs() {
        return Some(i128::MIN);
    }
    let magnitude = i128::try_from(magnitude).ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

fn bind_aggregate<'a>(
    aggregate: &'a Aggregate,
    fields: &[Field<'_>],
    variables: Option<&VariableLookup<'_>>,
    aggregates: &mut Vec<AggregatePlan<'a>>,
    explicit_group: bool,
) -> Result<TypedScalar<'a>, String> {
    let function = aggregate.function;
    let name = function.name();
    let factors = aggregate
        .factors
        .iter()
        .map(|factor| {
            bind_expression(factor, &mut |atom| match atom {
                Scalar::Column(column) => bind_column(fields, column, variables, |_| Ok(())),
                _ => Err("SQL does not permit nested aggregates".into()),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let product = factors.len() > 1;
    let numeric_total = matches!(function, AggregateFunction::Sum | AggregateFunction::Avg);
    if product || numeric_total {
        for factor in &factors {
            expect_type(
                &factor.column,
                ComparisonType::Number,
                &format!(
                    "SQL {name} requires a numeric field, got {}",
                    factor.column.name
                ),
            )?;
        }
    }
    let nullable = !explicit_group || factors.iter().any(|factor| factor.column.nullable);
    let column = if matches!(function, AggregateFunction::Count) {
        definition(name, b'N', 20, 0, false)
    } else if product || numeric_total {
        let currency = factors.iter().any(|factor| factor.column.kind == b'Y');
        let (kind, width) = if currency { (b'Y', 8) } else { (b'N', 20) };
        definition(name, kind, width, 4, nullable)
    } else {
        let mut column = factors[0].column.clone();
        optional_type(&column)?;
        column.name = name.into();
        column.nullable = nullable;
        column
    };
    let index = aggregates.len();
    check_shape(0, index + 1)?;
    aggregates.push(AggregatePlan {
        function,
        factors: factors.into_iter().map(|factor| factor.expr).collect(),
    });
    Ok(TypedScalar::new(
        BoundScalar::Aggregate(index, function, column.kind),
        column,
    ))
}

type Projections<'a> = (Vec<Expr<'a>>, Vec<Column>, HashMap<&'a str, usize>);

fn projections<'a>(
    select: &'a [Projection],
    fields: &[Field<'_>],
    variables: Option<&VariableLookup<'_>>,
    explicit_group: bool,
    aggregates: &mut Vec<AggregatePlan<'a>>,
    sources: &mut HashSet<usize>,
) -> Result<Projections<'a>, String> {
    let mut items = Vec::new();
    let mut columns = Vec::new();
    let mut aliases = HashMap::new();
    for projection in select {
        match projection {
            Projection::Expression(expr, alias) => {
                let item = bind_expression(expr, &mut |atom| match atom {
                    Scalar::Column(column) => bind_column(fields, column, variables, |index| {
                        sources.insert(index);
                        Ok(())
                    }),
                    Scalar::Aggregate(expr) => {
                        bind_aggregate(expr, fields, variables, aggregates, explicit_group)
                    }
                    _ => unreachable!("scalar atom"),
                })?;
                optional_type(&item.column)?;
                let mut definition = item.column;
                if let Some(alias) = alias {
                    aliases.insert(alias.as_str(), columns.len());
                    definition.name.clone_from(alias);
                } else if !matches!(expr, Scalar::Column(_)) {
                    definition.name = if definition.name == "EXP" {
                        format!("EXP_{}", columns.len() + 1)
                    } else {
                        format!("{}_EXP_{}", definition.name, columns.len() + 1)
                    };
                }
                items.push(item.expr);
                columns.push(definition);
            }
            Projection::Wildcard(table) => {
                let previous = columns.len();
                for (i, field) in fields.iter().enumerate() {
                    if table.as_deref().is_none_or(|table| table == field.table) {
                        comparison_type(&field.column)?;
                        sources.insert(i);
                        items.push(Rc::new(BoundScalar::Column(i)));
                        columns.push(field.column.clone());
                    }
                }
                if columns.len() == previous {
                    return Err("SQL wildcard has no matching fields".into());
                }
            }
        }
        check_shape(0, columns.len())?;
    }
    for (i, column) in columns.iter().enumerate() {
        if aliases
            .get(column.name.as_str())
            .is_some_and(|&index| index != i)
        {
            return Err(format!("duplicate SQL output alias {}", column.name));
        }
    }
    unique_names(&mut columns);
    Ok((items, columns, aliases))
}

fn unique_names(columns: &mut [Column]) {
    let mut counts = HashMap::new();
    for column in columns.iter() {
        *counts.entry(column.name.clone()).or_insert(0) += 1;
    }
    let mut taken: HashSet<_> = counts.keys().cloned().collect();
    let mut next_suffix = HashMap::new();
    for column in columns {
        if counts[&column.name] == 1 {
            continue;
        }
        let next = next_suffix.entry(column.name.clone()).or_insert(0);
        loop {
            let mut suffix = String::new();
            let mut ordinal = *next;
            *next += 1;
            loop {
                suffix.insert(0, char::from(b'A' + (ordinal % 26) as u8));
                if ordinal < 26 {
                    break;
                }
                ordinal = ordinal / 26 - 1;
            }
            let candidate = format!("{}_{suffix}", column.name);
            if taken.insert(candidate.clone()) {
                column.name = candidate;
                break;
            }
        }
    }
}

fn require_grouped(
    fields: &[Field<'_>],
    group: &HashSet<usize>,
    index: usize,
) -> Result<(), String> {
    if group.contains(&index) {
        Ok(())
    } else {
        Err(format!(
            "SQL column {} must appear in GROUP BY",
            fields[index].column.name
        ))
    }
}

struct Group<'a> {
    first: Option<usize>,
    aggregates: Vec<AggregateValue<'a>>,
}

fn aggregate<'a>(
    rows: &[Row<'a>],
    aggregates: &'a [AggregatePlan<'a>],
    width: usize,
    keys: &[usize],
    budget: &mut Budget,
) -> Result<Vec<Group<'a>>, String> {
    check_shape(0, width)?;
    let mut groups = Vec::new();
    let initialize = || aggregates.iter().map(AggregatePlan::initial).collect();

    // With no explicit GROUP BY, even an empty input has one aggregate row.
    if keys.is_empty() {
        groups.push(Group {
            first: (!rows.is_empty()).then_some(0),
            aggregates: initialize(),
        });
    }
    let mut indices = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let index = if keys.is_empty() {
            0
        } else {
            let key = keys
                .iter()
                .map(|&index| Key::read(row[index], budget))
                .collect::<Result<Vec<_>, _>>()?;
            match indices.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let index = groups.len();
                    check_shape(index + 1, width)?;
                    entry.insert(index);
                    groups.push(Group {
                        first: Some(i),
                        aggregates: initialize(),
                    });
                    index
                }
            }
        };
        for (state, plan) in groups[index].aggregates.iter_mut().zip(aggregates) {
            plan.accumulate(state, row, budget)?;
        }
    }
    Ok(groups)
}

enum SortExpression<'a> {
    Output(usize),
    Scalar(Expr<'a>),
}

struct SortOrder<'a> {
    expr: SortExpression<'a>,
    descending: bool,
}

fn output_column(column: &ColumnRef, fields: &[Field<'_>], columns: &[Column]) -> Option<usize> {
    if column.table.is_some() || fields.iter().any(|field| field.column.name == column.name) {
        return None;
    }
    columns.iter().position(|output| output.name == column.name)
}

fn bind_order<'a>(
    order_by: &'a [Order],
    fields: &[Field<'_>],
    columns: &[Column],
    bind: &mut impl FnMut(&'a Scalar) -> Result<TypedScalar<'a>, String>,
) -> Result<Vec<SortOrder<'a>>, String> {
    order_by
        .iter()
        .map(|order| {
            let expr = match &order.key {
                OrderKey::Position(position) if (1..=columns.len()).contains(position) => {
                    SortExpression::Output(position - 1)
                }
                OrderKey::Position(position) => {
                    return Err(format!("invalid SQL ORDER BY position {position}"));
                }
                OrderKey::Expression(expr) => {
                    if let Scalar::Column(column) = expr
                        && let Some(index) = output_column(column, fields, columns)
                    {
                        SortExpression::Output(index)
                    } else {
                        let value = bind(expr)?;
                        optional_type(&value.column)?;
                        SortExpression::Scalar(value.expr)
                    }
                }
            };
            Ok(SortOrder {
                expr,
                descending: order.descending,
            })
        })
        .collect()
}

type SortKey<'a> = Key<Cow<'a, [u8]>>;

struct OutputRow<'a> {
    values: Vec<Cow<'a, Value>>,
    keys: Vec<SortKey<'a>>,
}

fn sort_key<'a>(value: Cow<'a, Value>, budget: &mut Budget) -> Result<SortKey<'a>, String> {
    Ok(match value {
        Cow::Borrowed(value) => match Key::read(value, budget)? {
            Key::Text(bytes) => Key::Text(Cow::Borrowed(bytes)),
            Key::Null => Key::Null,
            Key::Number(value) => Key::Number(value),
            Key::Logical(value) => Key::Logical(value),
            Key::Date(value) => Key::Date(value),
        },
        Cow::Owned(Value::Text(mut bytes)) => {
            budget.spend(bytes.len() + 1)?;
            bytes.truncate(trim_padding(&bytes).len());
            Key::Text(Cow::Owned(bytes))
        }
        Cow::Owned(value) => match Key::read(&value, budget)? {
            Key::Null => Key::Null,
            Key::Number(value) => Key::Number(value),
            Key::Logical(value) => Key::Logical(value),
            Key::Date(value) => Key::Date(value),
            Key::Text(_) => unreachable!("owned text handled above"),
        },
    })
}

fn sort_keys<'a>(
    order: &'a [SortOrder<'_>],
    source: Option<&[&'a Value]>,
    aggregates: &[AggregateValue<'a>],
    values: &[Cow<'a, Value>],
    budget: &mut Budget,
) -> Result<Vec<SortKey<'a>>, String> {
    order
        .iter()
        .map(|order| {
            let value = match &order.expr {
                SortExpression::Output(index) => match values.get(*index) {
                    Some(value) => value.clone(),
                    None => Cow::Borrowed(source.ok_or("SQL ORDER BY has no source row")?[*index]),
                },
                SortExpression::Scalar(expr) => expr.read(source, aggregates, budget)?,
            };
            sort_key(value, budget)
        })
        .collect()
}

fn select_rows<'a, 'r>(
    input: impl Iterator<Item = (Option<&'r [&'a Value]>, Vec<AggregateValue<'a>>)>,
    items: &'a [Expr<'_>],
    order: &'a [SortOrder<'_>],
    having: Option<&BoundPredicate<'_>>,
    budget: &mut Budget,
) -> Result<Vec<OutputRow<'a>>, String>
where
    'a: 'r,
{
    let width = items.len() + order.len();
    let mut rows = Vec::new();
    for (source, aggregates) in input {
        if let Some(predicate) = having
            && predicate.evaluate(source, &aggregates, budget)? != Some(true)
        {
            continue;
        }
        check_shape(rows.len() + 1, width)?;
        let values = items
            .iter()
            .map(|item| item.read(source, &aggregates, budget))
            .collect::<Result<Vec<_>, _>>()?;
        let keys = sort_keys(order, source, &aggregates, &values, budget)?;
        rows.push(OutputRow { values, keys });
    }
    Ok(rows)
}

fn compare_keys(left: &[SortKey<'_>], right: &[SortKey<'_>], order: &[SortOrder<'_>]) -> Ordering {
    for ((left, right), order) in left.iter().zip(right).zip(order) {
        let comparison = left.cmp(right);
        if comparison != Ordering::Equal {
            return if order.descending {
                comparison.reverse()
            } else {
                comparison
            };
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin(name: &str, args: Vec<Scalar>) -> Scalar {
        Scalar::Function(scalar_function(name).unwrap().0, args)
    }

    fn number(value: i128) -> Value {
        Value::Number(value * DECIMAL_UNIT)
    }

    fn text(value: &str) -> Value {
        Value::Text(encode_windows_1252(value).unwrap())
    }

    fn eval(expr: &Scalar) -> Result<Value, String> {
        let scalar = bind_expression(expr, &mut |_| unreachable!("constant expression"))?;
        scalar
            .expr
            .read(None, &[], &mut Budget(MAX_WORK))
            .map(Cow::into_owned)
    }

    #[test]
    fn scalar_values_use_foxpro_string_date_and_fixed_point_numeric_behavior() {
        let date = Value::Date(*b"20240229");
        let exact = 90_071_992_547_409_931_234;
        for (name, args, expected) in [
            ("LEFTC", vec![text("ébc"), number(2)], text("éb")),
            ("RIGHTC", vec![text("aéà"), number(2)], text("éà")),
            (
                "SUBSTRC",
                vec![text("aébc"), number(2), number(2)],
                text("éb"),
            ),
            ("LENC", vec![text("éà")], number(2)),
            ("AT_C", vec![text("é"), text("Ééé"), number(2)], number(3)),
            ("PADR", vec![text("é"), number(3)], text("é  ")),
            ("PADL", vec![number(42), number(4), text("0")], text("0042")),
            (
                "PADC",
                vec![text("é"), number(6), text(".")],
                text("..é..."),
            ),
            (
                "STR",
                vec![Value::Number(123_400), number(7), number(2)],
                text("  12.34"),
            ),
            ("VAL", vec![text(" -12.3456xyz")], Value::Number(-123_456)),
            ("VAL", vec![text("$2.125")], Value::Number(21_250)),
            (
                "TRANSFORM",
                vec![Value::Logical(true), text("Y")],
                text("Y"),
            ),
            ("DTOC", vec![date.clone()], text("02/29/24")),
            ("DTOC", vec![date.clone(), Value::Null], text("20240229")),
            ("DTOS", vec![date.clone()], text("20240229")),
            ("YEAR", vec![date.clone()], number(2024)),
            ("MONTH", vec![date.clone()], number(2)),
            ("DAY", vec![date], number(29)),
            ("ABS", vec![Value::Number(-exact)], Value::Number(exact)),
            (
                "ROUND",
                vec![Value::Number(-123_450), number(2)],
                Value::Number(-123_500),
            ),
            ("ROUND", vec![number(-1250), number(-2)], number(-1300)),
            ("INT", vec![Value::Number(-129_900)], number(-12)),
            ("ROUND", vec![number(1), Value::Null], Value::Null),
            ("LENC", vec![Value::Null], Value::Null),
        ] {
            let expression = builtin(name, args.into_iter().map(Scalar::Literal).collect());
            assert_eq!(eval(&expression), Ok(expected), "{name}");
        }
    }

    #[test]
    fn iif_evaluates_only_the_selected_branch_and_treats_null_as_false() {
        let invalid = builtin(
            "SUBSTRC",
            vec![Scalar::Literal(text("é")), Scalar::Literal(number(0))],
        );
        let valid = Scalar::Literal(text("selected"));
        for (test, when_true, when_false) in [
            (Value::Logical(true), valid.clone(), invalid.clone()),
            (Value::Null, invalid, valid),
        ] {
            let expression = builtin("IIF", vec![Scalar::Literal(test), when_true, when_false]);
            assert_eq!(eval(&expression), Ok(text("selected")));
        }
    }

    #[test]
    fn scalar_functions_bind_in_projections_filters_group_filters_and_sort_keys() {
        let table = text_table(&[
            text("2é"),
            text("10é"),
            text("10é"),
            text("2é"),
            text("1é"),
            text("0é"),
            text("0é"),
            Value::Null,
        ]);
        let catalog = QueryTables([("T".into(), (None, table))].into());
        let mut query = parse("SELECT k FROM t GROUP BY k").unwrap();
        let k = || Scalar::Column(query.first.group_by[0].clone());
        let val = builtin("VAL", vec![k()]);
        query.first.select = vec![Projection::Expression(
            builtin("STR", vec![val.clone(), builtin("LENC", vec![k()])]),
            Some("CODE".into()),
        )];
        query.first.predicate = Some(Predicate::Compare(
            Comparison::Greater,
            val.clone(),
            Scalar::Literal(number(0)),
        ));
        query.first.having = Some(Predicate::Compare(
            Comparison::GreaterEqual,
            builtin(
                "ROUND",
                vec![
                    Scalar::Aggregate(Aggregate {
                        function: AggregateFunction::Count,
                        factors: Vec::new(),
                    }),
                    Scalar::Literal(number(0)),
                ],
            ),
            Scalar::Literal(number(2)),
        ));
        query.order_by = vec![Order {
            key: OrderKey::Expression(builtin("ABS", vec![val])),
            descending: true,
        }];
        let result = execute(&query, &catalog, EngineBehavior::V90, None).unwrap();
        assert_eq!(result.rows, vec![vec![text(" 10")], vec![text(" 2")]]);
        assert_eq!(result.columns[0].width, 3);
        assert!(result.to_dbf().is_ok());
    }

    fn text_table(rows: &[Value]) -> Relation {
        Relation {
            columns: vec![Column {
                name: "K".into(),
                kind: b'C',
                width: 4,
                scale: 0,
                nullable: true,
            }],
            rows: rows.iter().cloned().map(|value| vec![value]).collect(),
        }
    }

    #[test]
    fn join_ignores_null_keys_and_preserves_machine_equivalent_padding() {
        let left = text_table(&[Value::Null, Value::Text(b"A ".to_vec())]);
        let right = text_table(&[Value::Null, Value::Text(b"A   ".to_vec())]);
        let catalog = QueryTables([("L".into(), (None, left)), ("R".into(), (None, right))].into());
        let query = parse("SELECT * FROM l FULL JOIN r ON r.k=l.k ORDER BY 1,2").unwrap();
        let result = execute(&query, &catalog, EngineBehavior::V90, None).unwrap();
        assert_eq!(result.columns[0].name, "K_A");
        assert_eq!(result.columns[1].name, "K_B");
        assert_eq!(
            result.rows,
            [
                vec![Value::Null, Value::Null],
                vec![Value::Null, Value::Null],
                vec![Value::Text(b"A ".to_vec()), Value::Text(b"A   ".to_vec())],
            ]
        );
    }

    #[test]
    fn top_caps_rows_at_the_cutoff_with_engine_behavior_90() {
        let mut table = text_table(&[]);
        table.columns.push(Column {
            name: "ID".into(),
            kind: b'I',
            width: 4,
            scale: 0,
            nullable: false,
        });
        table.rows = [
            (b"A ".as_slice(), 1),
            (b"A   ".as_slice(), 2),
            (b"A".as_slice(), 2),
            (b"B".as_slice(), 2),
        ]
        .into_iter()
        .map(|(text, id)| vec![Value::Text(text.to_vec()), Value::Number(id * DECIMAL_UNIT)])
        .collect();
        let catalog = QueryTables([("T".into(), (None, table))].into());
        let query = parse("SELECT TOP 1 k FROM t ORDER BY 1,id DESC").unwrap();
        assert_eq!(
            execute(&query, &catalog, EngineBehavior::V90, None)
                .unwrap()
                .rows,
            [vec![Value::Text(b"A   ".to_vec())]]
        );
    }

    #[test]
    fn fixed_point_product_checks_the_scaled_result_and_rounds_half_away() {
        assert_eq!(multiply(i128::MIN, DECIMAL_UNIT), Some(i128::MIN));
        assert_eq!(multiply(i128::MAX, DECIMAL_UNIT), Some(i128::MAX));
        assert_eq!(multiply(i128::MIN, -DECIMAL_UNIT), None);
        assert_eq!(multiply(3, 5_000), Some(2));
        assert_eq!(multiply(-3, 5_000), Some(-2));
    }
}
