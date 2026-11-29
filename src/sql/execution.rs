use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use super::parser::*;
use super::{Column, QueryTables, Relation, Value};
use crate::data_session::EngineBehavior;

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
    if let Some(top) = query.top {
        if !(1..=32_767).contains(&top) {
            return Err("SQL TOP must be between 1 and 32767".into());
        }
        if query.order_by.is_empty() {
            return Err("SQL TOP requires ORDER BY".into());
        }
    }

    let mut budget = Budget(MAX_WORK);
    let mut input = source_rows(&query.from, catalog, &mut budget)?;
    if let Some(predicate) = &query.predicate {
        let predicate = bind_predicate(predicate, "WHERE", &mut |value| match value {
            Scalar::Column(column) => bind_source_column(&input.fields, column),
            Scalar::Literal(value) => Ok(bind_literal(value)),
            Scalar::Aggregate(_) => Err("SQL WHERE does not permit aggregates".into()),
        })?;
        let mut filtered = Vec::new();
        for row in input.rows {
            if predicate.evaluate(&row, &[], &mut budget)? == Some(true) {
                filtered.push(row);
            }
        }
        input.rows = filtered;
    }
    let mut sums = Vec::new();
    let mut aliases = HashMap::new();
    let (items, columns) = projections(
        &query.select,
        &input.fields,
        !query.group_by.is_empty(),
        &mut sums,
        &mut aliases,
    )?;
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
    let projected_sums = sums.len();
    let grouped = !group.is_empty() || !sums.is_empty();
    if grouped && behavior != EngineBehavior::V70 {
        for item in &items {
            if let Item::Column(index) = item {
                require_grouped(&input.fields, &group, *index)?;
            }
        }
    }

    let order = bind_order(&query.order_by, &input.fields, &columns, &items)?;
    if grouped && behavior != EngineBehavior::V70 {
        for order in &order {
            if let OrderColumn::Source(index) = order.column {
                require_grouped(&input.fields, &group, index)?;
            }
        }
    }

    let having = query
        .having
        .as_ref()
        .map(|predicate| {
            if group.is_empty() && grouped {
                return Err("SQL HAVING with an aggregate requires GROUP BY".into());
            }
            bind_predicate(predicate, "HAVING", &mut |value| match value {
                Scalar::Aggregate(expr) => {
                    if group.is_empty() {
                        return Err("SQL HAVING with an aggregate requires GROUP BY".into());
                    }
                    let (expr, currency, _) = NumberPlan::bind(expr, &input.fields)?;
                    let sum = sums.len();
                    sums.push(expr);
                    check_shape(
                        0,
                        sums.len() - projected_sums + items.len() + group_keys.len(),
                    )?;
                    Ok((
                        BoundScalar::Sum(sum, currency),
                        Ok(Some(ComparisonType::Number)),
                    ))
                }
                Scalar::Column(column) => {
                    let (value, kind) = if column.table.is_none()
                        && let Some(&index) = aliases.get(column.name.as_str())
                    {
                        (
                            match items[index] {
                                Item::Column(index) => BoundScalar::Column(index),
                                Item::Sum(index, currency) => BoundScalar::Sum(index, currency),
                            },
                            comparison_type(&columns[index]).map(Some),
                        )
                    } else {
                        bind_source_column(&input.fields, column)?
                    };
                    if grouped
                        && behavior != EngineBehavior::V70
                        && let BoundScalar::Column(index) = value
                    {
                        require_grouped(&input.fields, &group, index)?;
                    }
                    Ok((value, kind))
                }
                Scalar::Literal(value) => Ok(bind_literal(value)),
            })
        })
        .transpose()?;

    let mut result = if grouped {
        let width = items.len() + group_keys.len() + sums.len() - projected_sums;
        let groups = if input.rows.is_empty() && behavior != EngineBehavior::V90 {
            Vec::new()
        } else {
            aggregate(&input.rows, &sums, width, &group_keys, &mut budget)?
        };
        select_rows(
            groups
                .into_iter()
                .map(|group| (group.first.map(|i| input.rows[i].as_slice()), group.sums)),
            &items,
            &order,
            having.as_ref(),
            &mut budget,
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
            &mut budget,
        )?
    };

    if !order.is_empty() {
        budget.sort(&result, order.len())?;
        result.sort_by(|left, right| compare_rows(left, right, &order));
    }
    if let Some(top) = query.top
        && result.len() > top
    {
        let end = if behavior == EngineBehavior::V90 {
            top
        } else {
            top + result[top..]
                .iter()
                .take_while(|row| compare_rows(&result[top - 1], row, &order) == Ordering::Equal)
                .count()
        };
        result.truncate(end);
    }

    let mut remaining_text = MAX_RESULT_TEXT;
    let rows = result
        .into_iter()
        .map(|row| {
            row.values
                .into_iter()
                .map(|value| {
                    if let Value::Text(bytes) = value.as_ref() {
                        remaining_text = remaining_text
                            .checked_sub(bytes.len())
                            .ok_or("SQL result text limit exceeded")?;
                    }
                    Ok(value.into_owned())
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Relation { columns, rows })
}

struct Budget(usize);

impl Budget {
    fn spend(&mut self, units: usize) -> Result<(), String> {
        self.0 = self.0.checked_sub(units).ok_or("SQL work limit exceeded")?;
        Ok(())
    }

    fn sort(&mut self, rows: &[OutputRow<'_>], key_count: usize) -> Result<(), String> {
        if rows.len() < 2 {
            return Ok(());
        }
        let mut widths = vec![1; key_count];
        for row in rows {
            for (width, key) in widths.iter_mut().zip(&row.keys) {
                if let Key::Text(text) = key {
                    *width = (*width).max(text.len() + 1);
                }
            }
        }
        let cost = widths
            .into_iter()
            .sum::<usize>()
            .saturating_mul(rows.len())
            .saturating_mul(1 + rows.len().ilog2() as usize);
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

#[derive(PartialEq, Eq)]
enum ComparisonType {
    Text,
    Number,
    Logical,
    Date,
}

fn comparison_type(column: &Column) -> Result<ComparisonType, String> {
    match column.kind {
        b'C' => Ok(ComparisonType::Text),
        b'F' | b'I' | b'N' | b'Y' => Ok(ComparisonType::Number),
        b'L' => Ok(ComparisonType::Logical),
        b'D' => Ok(ComparisonType::Date),
        _ => Err(format!("unsupported SQL comparison for {}", column.name)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key<'a> {
    Null,
    Text(&'a [u8]),
    Number(i128),
    Logical(bool),
    Date([u8; 8]),
}

impl<'a> Key<'a> {
    fn read(value: &'a Value, budget: &mut Budget) -> Result<Self, String> {
        let size = match value {
            Value::Text(bytes) => bytes.len() + 1,
            _ => 1,
        };
        budget.spend(size)?;
        Ok(match value {
            Value::Null => Self::Null,
            Value::Text(bytes) => {
                let end = bytes.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1);
                Self::Text(&bytes[..end])
            }
            Value::Number(value) => Self::Number(*value),
            Value::Currency(value) => Self::Number(i128::from(*value)),
            Value::Logical(value) => Self::Logical(*value),
            Value::Date(value) => Self::Date(*value),
        })
    }
}

enum BoundScalar<'a> {
    Column(usize),
    Literal(&'a Value),
    Sum(usize, bool),
}

type TypedScalar<'a> = (BoundScalar<'a>, Result<Option<ComparisonType>, String>);

impl BoundScalar<'_> {
    fn read<'row>(
        &'row self,
        row: &[&'row Value],
        sums: &[Option<i128>],
    ) -> Result<Cow<'row, Value>, String> {
        Ok(match self {
            Self::Column(index) => Cow::Borrowed(row[*index]),
            Self::Literal(value) => Cow::Borrowed(value),
            Self::Sum(index, currency) => Cow::Owned(sum_value(sums[*index], *currency)?),
        })
    }
}

fn bind_source_column<'a>(
    fields: &[Field<'_>],
    column: &ColumnRef,
) -> Result<TypedScalar<'a>, String> {
    let index = resolve(fields, column)?;
    Ok((
        BoundScalar::Column(index),
        comparison_type(&fields[index].column).map(Some),
    ))
}

fn bind_literal(value: &Value) -> TypedScalar<'_> {
    let kind = match value {
        Value::Null => None,
        Value::Text(_) => Some(ComparisonType::Text),
        Value::Number(_) | Value::Currency(_) => Some(ComparisonType::Number),
        Value::Logical(_) => Some(ComparisonType::Logical),
        Value::Date(_) => Some(ComparisonType::Date),
    };
    (BoundScalar::Literal(value), Ok(kind))
}

fn bind_predicate<'a>(
    predicate: &'a Predicate<Scalar>,
    clause: &str,
    bind: &mut impl FnMut(&'a Scalar) -> Result<TypedScalar<'a>, String>,
) -> Result<Predicate<BoundScalar<'a>>, String> {
    Ok(match predicate {
        Predicate::And(terms) => Predicate::And(
            terms
                .iter()
                .map(|term| bind_predicate(term, clause, bind))
                .collect::<Result<_, _>>()?,
        ),
        Predicate::Or(terms) => Predicate::Or(
            terms
                .iter()
                .map(|term| bind_predicate(term, clause, bind))
                .collect::<Result<_, _>>()?,
        ),
        Predicate::Not(term) => Predicate::Not(Box::new(bind_predicate(term, clause, bind)?)),
        Predicate::Logical(value) => {
            let (value, kind) = bind(value)?;
            if !matches!(kind?, None | Some(ComparisonType::Logical)) {
                return Err(format!("SQL {clause} requires a logical expression"));
            }
            Predicate::Logical(value)
        }
        Predicate::Compare(op, left, right) => {
            let (left, left_kind) = bind(left)?;
            let (right, right_kind) = bind(right)?;
            if let (Some(left), Some(right)) = (left_kind?, right_kind?)
                && left != right
            {
                return Err(format!(
                    "SQL {clause} comparison requires matching field types"
                ));
            }
            Predicate::Compare(*op, left, right)
        }
        Predicate::IsNull(value) => Predicate::IsNull(bind(value)?.0),
    })
}

impl Predicate<BoundScalar<'_>> {
    fn evaluate(
        &self,
        row: &[&Value],
        sums: &[Option<i128>],
        budget: &mut Budget,
    ) -> Result<Option<bool>, String> {
        budget.spend(1)?;
        match self {
            Self::And(terms) => Self::evaluate_terms(terms, false, row, sums, budget),
            Self::Or(terms) => Self::evaluate_terms(terms, true, row, sums, budget),
            Self::Not(term) => Ok(term.evaluate(row, sums, budget)?.map(|value| !value)),
            Self::Logical(value) => match value.read(row, sums)?.as_ref() {
                Value::Logical(value) => Ok(Some(*value)),
                Value::Null => Ok(None),
                _ => Err("SQL predicate requires a logical expression".into()),
            },
            Self::IsNull(value) => Ok(Some(matches!(value.read(row, sums)?.as_ref(), Value::Null))),
            Self::Compare(op, left, right) => {
                let (left, right) = (left.read(row, sums)?, right.read(row, sums)?);
                if matches!(left.as_ref(), Value::Null) || matches!(right.as_ref(), Value::Null) {
                    return Ok(None);
                }
                let order =
                    Key::read(left.as_ref(), budget)?.cmp(&Key::read(right.as_ref(), budget)?);
                Ok(Some(match op {
                    Comparison::Equal => order.is_eq(),
                    Comparison::NotEqual => order.is_ne(),
                    Comparison::Less => order.is_lt(),
                    Comparison::LessEqual => order.is_le(),
                    Comparison::Greater => order.is_gt(),
                    Comparison::GreaterEqual => order.is_ge(),
                }))
            }
        }
    }

    fn evaluate_terms(
        terms: &[Self],
        decisive: bool,
        row: &[&Value],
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

    let mut index: HashMap<Key<'_>, Vec<usize>> = HashMap::new();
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

enum Item {
    Column(usize),
    Sum(usize, bool),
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

fn projections<'a>(
    select: &'a [Projection],
    fields: &[Field<'_>],
    explicit_group: bool,
    sums: &mut Vec<NumberPlan>,
    aliases: &mut HashMap<&'a str, usize>,
) -> Result<(Vec<Item>, Vec<Column>), String> {
    let mut items = Vec::new();
    let mut columns = Vec::new();
    for projection in select {
        match projection {
            Projection::Column(column, alias) => {
                let i = resolve(fields, column)?;
                comparison_type(&fields[i].column)?;
                items.push(Item::Column(i));
                let mut definition = fields[i].column.clone();
                if let Some(alias) = alias {
                    aliases.insert(alias.as_str(), columns.len());
                    definition.name.clone_from(alias);
                }
                columns.push(definition);
            }
            Projection::Wildcard(table) => {
                let previous = columns.len();
                for (i, field) in fields.iter().enumerate() {
                    if table.as_deref().is_none_or(|table| table == field.table) {
                        comparison_type(&field.column)?;
                        items.push(Item::Column(i));
                        columns.push(field.column.clone());
                    }
                }
                if columns.len() == previous {
                    return Err("SQL wildcard has no matching fields".into());
                }
            }
            Projection::Aggregate(expr, alias) => {
                let (expr, currency, nullable) = NumberPlan::bind(expr, fields)?;
                let count = matches!(expr, NumberPlan::Count(_));
                items.push(Item::Sum(sums.len(), currency));
                sums.push(expr);
                if let Some(alias) = alias {
                    aliases.insert(alias.as_str(), columns.len());
                }
                columns.push(Column {
                    name: alias.clone().unwrap_or_else(|| {
                        format!(
                            "{}_EXP_{}",
                            if count { "COUNT" } else { "SUM" },
                            columns.len() + 1
                        )
                    }),
                    kind: if currency { b'Y' } else { b'N' },
                    width: if currency { 8 } else { 20 },
                    scale: if count { 0 } else { 4 },
                    nullable: !count && (nullable || !explicit_group),
                });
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
    Ok((items, columns))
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

enum OrderColumn {
    Output(usize),
    Source(usize),
}

struct SortOrder {
    column: OrderColumn,
    descending: bool,
}

fn bind_order(
    order_by: &[Order],
    fields: &[Field<'_>],
    columns: &[Column],
    items: &[Item],
) -> Result<Vec<SortOrder>, String> {
    order_by
        .iter()
        .map(|order| {
            let column = match &order.key {
                OrderKey::Position(position) if (1..=columns.len()).contains(position) => {
                    OrderColumn::Output(position - 1)
                }
                OrderKey::Position(position) => {
                    return Err(format!("invalid SQL ORDER BY position {position}"));
                }
                OrderKey::Column(column) => {
                    let original = resolve(fields, column);
                    if let Ok(index) = original {
                        OrderColumn::Source(index)
                    } else if column.table.is_none()
                        && let Some(i) =
                            columns.iter().position(|output| output.name == column.name)
                    {
                        match items[i] {
                            Item::Column(index) => OrderColumn::Source(index),
                            Item::Sum(..) => OrderColumn::Output(i),
                        }
                    } else {
                        return Err(original.expect_err("unresolved ORDER BY column"));
                    }
                }
            };
            let definition = match column {
                OrderColumn::Output(i) => &columns[i],
                OrderColumn::Source(i) => &fields[i].column,
            };
            comparison_type(definition)?;
            Ok(SortOrder {
                column,
                descending: order.descending,
            })
        })
        .collect()
}

struct OutputRow<'a> {
    values: Vec<Cow<'a, Value>>,
    keys: Vec<Key<'a>>,
}

fn select_rows<'a, 'r>(
    input: impl Iterator<Item = (Option<&'r [&'a Value]>, Vec<Option<i128>>)>,
    items: &[Item],
    order: &[SortOrder],
    having: Option<&Predicate<BoundScalar<'_>>>,
    budget: &mut Budget,
) -> Result<Vec<OutputRow<'a>>, String>
where
    'a: 'r,
{
    let width = items.len() + order.len();
    let mut rows = Vec::new();
    for (source, sums) in input {
        if let Some(predicate) = having
            && predicate.evaluate(source.unwrap_or_default(), &sums, budget)? != Some(true)
        {
            continue;
        }
        check_shape(rows.len() + 1, width)?;
        budget.spend(items.len())?;
        let values = items
            .iter()
            .map(|item| match *item {
                Item::Column(index) => Ok(Cow::Borrowed(
                    source.ok_or("SQL column has no source row")?[index],
                )),
                Item::Sum(index, currency) => Ok(Cow::Owned(sum_value(sums[index], currency)?)),
            })
            .collect::<Result<Vec<_>, String>>()?;
        let keys = order
            .iter()
            .map(|order| match order.column {
                OrderColumn::Source(index) => Key::read(
                    source.ok_or("SQL ORDER BY has no source row")?[index],
                    budget,
                ),
                OrderColumn::Output(index) => match values[index] {
                    Cow::Borrowed(value) => Key::read(value, budget),
                    Cow::Owned(Value::Currency(value)) => Ok(Key::Number(i128::from(value))),
                    Cow::Owned(Value::Number(value)) => Ok(Key::Number(value)),
                    Cow::Owned(Value::Null) => Ok(Key::Null),
                    _ => Err("unsupported SQL ORDER BY expression".into()),
                },
            })
            .collect::<Result<Vec<_>, _>>()?;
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

fn compare_rows(left: &OutputRow<'_>, right: &OutputRow<'_>, order: &[SortOrder]) -> Ordering {
    for ((left, right), order) in left.keys.iter().zip(&right.keys).zip(order) {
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
