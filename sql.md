# Read-only SQL profile

The SQL command executes its own query plan over the named DBFs. Pass a directory containing the input tables. For a query using `database!table`, pass the corresponding name through `--database`. Database qualification scopes name lookup. The command opens the DBFs directly and leaves the database container, indexes and memo sidecars unopened.

```sh
cargo run --locked -- sql query /path/to/query.qpr --data-dir /path/to/dbfs --database example
cargo run --locked -- sql query /path/to/query.qpr --data-dir /path/to/dbfs --format html > result.html
```

## Supported clauses

- One `SELECT`, with named columns, `*`, `alias.*`, and `SUM` over numeric columns or products of columns.
- `FROM` with optional `database!table` qualification and explicit `AS` aliases.
- Inner, left, right and full equijoins, including nested Visual FoxPro join syntax.
- `WHERE` supports comparisons and `IS [NOT] NULL` over supported columns and literals, with `NOT`, `AND`, `OR`, and three-valued evaluation after joins.
- `GROUP BY` columns, `ORDER BY` selected columns or positions with `ASC` or `DESC`, and `TOP` row counts.

The initial profile uses fixed-width Visual FoxPro tables, Windows-1252 text or unmarked tables in that session, binary MACHINE text comparison and `SET DELETED ON`. It follows engine behavior 90 for `TOP`. The output preserves character field padding and distinguishes SQL nulls from empty values. Currency is held as signed units of 0.0001. Decimal input is limited to four fractional digits. Result order is defined by `ORDER BY`. A query without ordering has no order guarantee. [SET ENGINEBEHAVIOR](https://www.vfphelp.com/vfp9/html/23b309b9-92ce-410c-9dd1-227c7f59c047.htm)

## Output and evidence

TSV carries column name, type, width, scale and nullability. Rows use `N` for NULL and a `V` prefix for non-null values. Text escapes backslashes and bytes outside printable ASCII. Currency uses four fractional digits. HTML is a standalone read-only result table with a row count and up to 250 rows. TSV emits all rows within execution limits.

The checked-in tests use independently authored fixed-width tables to exercise joins, null extension, duplicate names, arithmetic and grouping. The compatibility target is Visual FoxPro 9.0 SP2. Non-currency aggregate metadata is provisional. Broader predicate operands, UNION, mutation, database metadata resolution, sidecar evaluation and broader expression syntax remain outside this SQL profile. The visual result table is an export view. Form execution and the IDE are separate milestones.

## HAVING

The read-only profile evaluates supported HAVING predicates after grouping and before ordering or TOP. Supported operands include grouping columns, unambiguous explicit aliases and SUM over supported numeric inputs. Queries without grouping or aggregates can use row-wise HAVING. Tests exercise the predicate order and three-valued logic. [HAVING Clause](https://www.vfphelp.com/vfp9/_5wn12per7.htm)
