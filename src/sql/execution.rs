use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::parser::*;
use super::{Column, QueryTables, Relation, Value};
use crate::data_session::EngineBehavior;
use crate::prg::stdlib::{filesys, strings, xml_cursor};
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
) -> Result<Relation, String> {
    let mut budget = Budget(MAX_WORK);
    if query.unions.is_empty() {
        let mut relation = execute_core(
            &query.first,
            catalog,
            &query.order_by,
            behavior,
            &mut budget,
        )?;
        resolve_null_columns(&mut relation.columns);
        return Ok(relation);
    }

    let mut relation = execute_core(&query.first, catalog, &[], behavior, &mut budget)?;
    for (all, operand) in &query.unions {
        let right = execute_core(operand, catalog, &[], behavior, &mut budget)?;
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
                Scalar::Column(column) => bind_source_column(&fields, column),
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
            Scalar::Column(column) => bind_source_column(&input.fields, column),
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
    let mut sums = Vec::new();
    let mut projected_sources = HashSet::new();
    let (items, columns, aliases) = projections(
        &query.select,
        &input.fields,
        !group.is_empty(),
        &mut sums,
        &mut projected_sources,
    )?;
    let projected_sums = sums.len();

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
                let index = resolve(&input.fields, column)?;
                ordered_sources.insert(index);
                Ok(source_column(&input.fields, index))
            }
            Scalar::Aggregate(expr) => {
                bind_aggregate(expr, &input.fields, &mut sums, !group.is_empty())
            }
            _ => unreachable!("scalar atom"),
        })
    })?;
    let grouped = !group.is_empty() || !sums.is_empty();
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
                    bind_aggregate(expr, &input.fields, &mut sums, true)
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
                    let index = resolve(&input.fields, column)?;
                    if grouped && behavior != EngineBehavior::V70 {
                        require_grouped(&input.fields, &group, index)?;
                    }
                    Ok(source_column(&input.fields, index))
                }
                _ => unreachable!("scalar atom"),
            })
        })
        .transpose()?;

    let mut result = if grouped {
        let width = items.len() + group_keys.len() + sums.len() - projected_sums;
        let groups = if input.rows.is_empty() && behavior != EngineBehavior::V90 {
            Vec::new()
        } else {
            aggregate(&input.rows, &sums, width, &group_keys, budget)?
        };
        select_rows(
            groups
                .into_iter()
                .map(|group| (group.first.map(|i| input.rows[i].as_slice()), group.sums)),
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
        .map(|row| row.values.into_iter().map(Cow::into_owned).collect())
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
    first.map(|(i, _)| i).ok_or_else(|| {
        let name = match &column.table {
            Some(table) => format!("{table}.{}", column.name),
            None => column.name.clone(),
        };
        format!("unknown SQL column {name}")
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComparisonType {
    Text,
    Number,
    Logical,
    Date,
}

fn comparison_type(column: &Column) -> Result<ComparisonType, String> {
    match column.kind {
        b'C' | b'V' => Ok(ComparisonType::Text),
        b'F' | b'I' | b'N' | b'Y' => Ok(ComparisonType::Number),
        b'L' => Ok(ComparisonType::Logical),
        b'D' => Ok(ComparisonType::Date),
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
    Literal(&'a Value),
    Sum(usize, bool),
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

fn bind_source_column<'a>(
    fields: &[Field<'_>],
    column: &ColumnRef,
) -> Result<TypedScalar<'a>, String> {
    Ok(source_column(fields, resolve(fields, column)?))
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
        Scalar::Literal(value) => {
            TypedScalar::new(BoundScalar::Literal(value), literal_column(value))
        }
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
        Function::String(name) => {
            let input = &args[0].column;
            expect_type(
                input,
                ComparisonType::Text,
                "SQL string function requires a character value",
            )?;
            if matches!(name, "LEFT" | "RIGHT" | "SUBSTR") {
                for arg in &args[1..] {
                    expect_type(
                        &arg.column,
                        ComparisonType::Number,
                        "SQL string function requires a numeric position or length",
                    )?;
                }
            }
            let nullable = args.iter().any(|arg| arg.column.nullable);
            definition(name, b'C', input.width, 0, nullable)
        }
    };
    column.name = match function {
        Function::Nvl => "NVL",
        Function::Icase => "ICASE",
        _ => return Ok(column),
    }
    .into();
    Ok(column)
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
        sums: &[Option<i128>],
        budget: &mut Budget,
    ) -> Result<Cow<'row, Value>, String> {
        budget.spend(1)?;
        Ok(match self {
            Self::Column(index) => {
                Cow::Borrowed(row.ok_or("SQL column has no source row")?[*index])
            }
            Self::Literal(value) => Cow::Borrowed(value),
            Self::Sum(index, currency) => Cow::Owned(sum_value(sums[*index], *currency)?),
            Self::Cast(value, target) => {
                let value = value.read(row, sums, budget)?;
                Cow::Owned(cast_value(value.as_ref(), *target, budget)?)
            }
            Self::Predicate(predicate) => Cow::Owned(
                predicate
                    .evaluate(row, sums, budget)?
                    .map_or(Value::Null, Value::Logical),
            ),
            Self::Function(function, args, kind) => {
                eval_function(*function, *kind, args, row, sums, budget)?
            }
        })
    }
}

fn eval_function<'row>(
    function: Function,
    kind: u8,
    args: &'row [Expr<'_>],
    row: Option<&[&'row Value]>,
    sums: &[Option<i128>],
    budget: &mut Budget,
) -> Result<Cow<'row, Value>, String> {
    let value = match function {
        Function::Nvl => {
            let first = args[0].read(row, sums, budget)?;
            if matches!(first.as_ref(), Value::Null) {
                args[1].read(row, sums, budget)?
            } else {
                first
            }
        }
        Function::Icase => {
            let (pairs, default) = args.as_chunks::<2>();
            let mut selected = default.first();
            for [test, value] in pairs {
                let test = test.read(row, sums, budget)?;
                if matches!(test.as_ref(), Value::Logical(true)) {
                    selected = Some(value);
                    break;
                }
            }
            match selected {
                Some(value) => value.read(row, sums, budget)?,
                None => Cow::Borrowed(&Value::Null),
            }
        }
        Function::Empty => {
            let value = args[0].read(row, sums, budget)?;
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
            use strings::StdVal;
            let args = args
                .iter()
                .map(|arg| {
                    Ok(match arg.read(row, sums, budget)?.as_ref() {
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
            Cow::Owned(
                match strings::eval_string_function(name, &args).expect("SQL string function")? {
                    StdVal::Character(text) => Value::Text(
                        encode_windows_1252(&text)
                            .ok_or("SQL string result requires Windows-1252")?,
                    ),
                    StdVal::Null => Value::Null,
                    _ => unreachable!("SQL character function"),
                },
            )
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

impl BoundPredicate<'_> {
    fn evaluate(
        &self,
        row: Option<&[&Value]>,
        sums: &[Option<i128>],
        budget: &mut Budget,
    ) -> Result<Option<bool>, String> {
        budget.spend(1)?;
        match self {
            Self::And(terms) => Self::evaluate_terms(terms, false, row, sums, budget),
            Self::Or(terms) => Self::evaluate_terms(terms, true, row, sums, budget),
            Self::Not(term) => Ok(term.evaluate(row, sums, budget)?.map(|value| !value)),
            Self::Logical(value) => match value.read(row, sums, budget)?.as_ref() {
                Value::Logical(value) => Ok(Some(*value)),
                Value::Null => Ok(None),
                _ => Err("SQL predicate requires a logical expression".into()),
            },
            Self::IsNull(value) => Ok(Some(matches!(
                value.read(row, sums, budget)?.as_ref(),
                Value::Null
            ))),
            Self::Compare(op, left, right) => {
                let left = left.read(row, sums, budget)?;
                let right = right.read(row, sums, budget)?;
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
                let left = left.read(row, sums, budget)?;
                let right = right.read(row, sums, budget)?;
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
                let value = value.read(row, sums, budget)?;
                let lower = lower.read(row, sums, budget)?;
                let lower = compare_values(&value, &lower, budget)?.map(Ordering::is_ge);
                if lower == Some(false) {
                    return Ok(lower);
                }
                let upper = upper.read(row, sums, budget)?;
                let upper = compare_values(&value, &upper, budget)?.map(Ordering::is_le);
                Ok(if upper == Some(false) {
                    upper
                } else {
                    lower.zip(upper).map(|(a, b)| a && b)
                })
            }
            Self::In(value, list) => {
                let value = value.read(row, sums, budget)?;
                let mut unknown = matches!(value.as_ref(), Value::Null);
                for item in list {
                    let item = item.read(row, sums, budget)?;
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

    fn evaluate_terms(
        terms: &[Self],
        decisive: bool,
        row: Option<&[&Value]>,
        sums: &[Option<i128>],
        budget: &mut Budget,
    ) -> Result<Option<bool>, String> {
        let mut unknown = false;
        for term in terms {
            let value = term.evaluate(row, sums, budget)?;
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
    let adjustment = if fraction.abs() * 2 >= factor {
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

enum NumberPlan {
    Column(usize),
    Count(Option<usize>),
    Multiply(Box<Self>, Box<Self>),
}

impl NumberPlan {
    fn bind(expr: &NumberExpr, fields: &[Field<'_>]) -> Result<(Self, bool, bool), String> {
        match expr {
            NumberExpr::Count(column) => Ok((
                Self::Count(
                    column
                        .as_ref()
                        .map(|column| resolve(fields, column))
                        .transpose()?,
                ),
                false,
                false,
            )),
            NumberExpr::Column(column) => {
                let index = resolve(fields, column)?;
                let field = &fields[index].column;
                if !matches!(field.kind, b'I' | b'N' | b'F' | b'Y') {
                    return Err(format!(
                        "SQL SUM requires a numeric field, got {}",
                        field.name
                    ));
                }
                Ok((Self::Column(index), field.kind == b'Y', field.nullable))
            }
            NumberExpr::Multiply(left, right) => {
                let (left, left_currency, left_nullable) = Self::bind(left, fields)?;
                let (right, right_currency, right_nullable) = Self::bind(right, fields)?;
                Ok((
                    Self::Multiply(Box::new(left), Box::new(right)),
                    left_currency || right_currency,
                    left_nullable || right_nullable,
                ))
            }
        }
    }

    fn evaluate(&self, row: &[&Value], budget: &mut Budget) -> Result<Option<i128>, String> {
        budget.spend(1)?;
        match self {
            Self::Count(column) => Ok(Some(
                if column.is_none_or(|index| !matches!(row[index], Value::Null)) {
                    DECIMAL_UNIT
                } else {
                    0
                },
            )),
            Self::Column(index) => match row[*index] {
                Value::Null => Ok(None),
                Value::Currency(value) => Ok(Some(i128::from(*value))),
                Value::Number(value) => Ok(Some(*value)),
                _ => Err("SQL SUM requires a numeric value".into()),
            },
            Self::Multiply(left, right) => {
                match (left.evaluate(row, budget)?, right.evaluate(row, budget)?) {
                    (Some(left), Some(right)) => multiply(left, right)
                        .map(Some)
                        .ok_or_else(|| "SQL multiplication overflow".into()),
                    _ => Ok(None),
                }
            }
        }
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
    expr: &NumberExpr,
    fields: &[Field<'_>],
    sums: &mut Vec<NumberPlan>,
    explicit_group: bool,
) -> Result<TypedScalar<'a>, String> {
    let (expr, currency, nullable) = NumberPlan::bind(expr, fields)?;
    let count = matches!(expr, NumberPlan::Count(_));
    let index = sums.len();
    check_shape(0, index + 1)?;
    sums.push(expr);
    Ok(TypedScalar::new(
        BoundScalar::Sum(index, currency),
        definition(
            if count { "COUNT" } else { "SUM" },
            if currency { b'Y' } else { b'N' },
            if currency { 8 } else { 20 },
            if count { 0 } else { 4 },
            !count && (nullable || !explicit_group),
        ),
    ))
}

type Projections<'a> = (Vec<Expr<'a>>, Vec<Column>, HashMap<&'a str, usize>);

fn projections<'a>(
    select: &'a [Projection],
    fields: &[Field<'_>],
    explicit_group: bool,
    sums: &mut Vec<NumberPlan>,
    sources: &mut HashSet<usize>,
) -> Result<Projections<'a>, String> {
    let mut items = Vec::new();
    let mut columns = Vec::new();
    let mut aliases = HashMap::new();
    for projection in select {
        match projection {
            Projection::Expression(expr, alias) => {
                let item = bind_expression(expr, &mut |atom| match atom {
                    Scalar::Column(column) => {
                        let index = resolve(fields, column)?;
                        sources.insert(index);
                        Ok(source_column(fields, index))
                    }
                    Scalar::Aggregate(expr) => bind_aggregate(expr, fields, sums, explicit_group),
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

struct Group {
    first: Option<usize>,
    sums: Vec<Option<i128>>,
}

fn aggregate(
    rows: &[Row<'_>],
    sums: &[NumberPlan],
    width: usize,
    keys: &[usize],
    budget: &mut Budget,
) -> Result<Vec<Group>, String> {
    check_shape(0, width)?;
    let mut groups = Vec::new();
    let initialize = || {
        sums.iter()
            .map(|plan| matches!(plan, NumberPlan::Count(_)).then_some(0))
            .collect()
    };

    // With no explicit GROUP BY, even an empty input has one aggregate row.
    if keys.is_empty() {
        groups.push(Group {
            first: (!rows.is_empty()).then_some(0),
            sums: initialize(),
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
                        sums: initialize(),
                    });
                    index
                }
            }
        };
        for (sum, expr) in groups[index].sums.iter_mut().zip(sums) {
            if let Some(value) = expr.evaluate(row, budget)? {
                *sum = Some(
                    sum.unwrap_or(0)
                        .checked_add(value)
                        .ok_or("SQL SUM overflow")?,
                );
            }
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
    sums: &[Option<i128>],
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
                SortExpression::Scalar(expr) => expr.read(source, sums, budget)?,
            };
            sort_key(value, budget)
        })
        .collect()
}

fn select_rows<'a, 'r>(
    input: impl Iterator<Item = (Option<&'r [&'a Value]>, Vec<Option<i128>>)>,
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
    for (source, sums) in input {
        if let Some(predicate) = having
            && predicate.evaluate(source, &sums, budget)? != Some(true)
        {
            continue;
        }
        check_shape(rows.len() + 1, width)?;
        let values = items
            .iter()
            .map(|item| item.read(source, &sums, budget))
            .collect::<Result<Vec<_>, _>>()?;
        let keys = sort_keys(order, source, &sums, &values, budget)?;
        rows.push(OutputRow { values, keys });
    }
    Ok(rows)
}

fn sum_value(sum: Option<i128>, currency: bool) -> Result<Value, String> {
    Ok(match sum {
        Some(value) if currency => {
            Value::Currency(i64::try_from(value).map_err(|_| "SQL Currency SUM overflow")?)
        }
        Some(value) => Value::Number(value),
        None => Value::Null,
    })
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
        let result = execute(&query, &catalog, EngineBehavior::V90).unwrap();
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
            execute(&query, &catalog, EngineBehavior::V90).unwrap().rows,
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
