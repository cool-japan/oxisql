//! What the planner supposes about a table that `ANALYZE` has not seen.
//!
//! Without statistics the engine takes ten rows for the first column of a `UNIQUE` or a primary key over several columns, as SQLite
//! does. For an index of which two columns are given it multiplies its guesses for each column, and comes to a hundred. So in a table
//! with `PRIMARY KEY (tenant, id)` and an index on `(tenant, owner)`, a search for `tenant` and `owner` reads all rows of the tenant,
//! and a join does that for each row. Here every index gets the numbers that SQLite supposes (`sqlite3DefaultRowEst`): each further
//! column that is given makes an index better. They are in the memory of the connection only. The file is not changed, and an index with
//! results of `ANALYZE` keeps those.
//!
//! `ANALYZE` counts the rows of each index. The engine takes the number of the first one for the whole table. If that is a partial
//! index without rows, the table seems to be empty, and even a search for a key reads all of it. Here, as in SQLite, only an index
//! that has all rows says how many there are. If `ANALYZE` has seen an empty table, there is nothing but zeros for its partial indexes, and
//! the table counts as one that nobody has counted.

use turso_core::namespace::NamespaceId;
use turso_core::schema::{Index, Schema};

/// Rows of a table: the engine's own number.
const ROWS: u64 = 1_000_000;
/// With [`FIRST`] rows for a value, one value in the first column of an index is one in a thousand: the engine's own number, too.
const ROWS_OF_INDEX: u64 = 10_000;
/// Rows for a value in the first column of an index, in the first two, and so on.
const FIRST: [u64; 5] = [10, 9, 8, 7, 6];
/// The same for all columns after those.
const FURTHER: u64 = 5;

/// Gives all indexes their numbers, except those that have some.
pub(crate) fn fill(schema: &mut Schema) {
    let (mut new, mut counted, mut empty) = (Vec::new(), Vec::new(), Vec::new());
    for index in schema.all_indexes() {
        let known = schema
            .analyze_stats
            .table_stats(NamespaceId::ROOT, &index.table_name)
            .and_then(|table| table.index_stat(&index.name));
        let table = index.table_name.to_string();
        let supposed = supposed(index);
        let Some(known) = known else {
            new.push((table, index.name.as_str().to_owned(), supposed));
            continue;
        };
        // They can be from here: the schema has changed since then.
        let is_supposed = known.total_rows == Some(ROWS_OF_INDEX)
            && known.avg_rows_per_distinct_prefix == supposed;
        if !is_supposed && index.where_clause.is_none() && index.index_method.is_none() {
            counted.extend(known.total_rows.map(|rows| (table, rows)));
        } else if !is_supposed && known.total_rows == Some(0) {
            empty.push(table);
        }
    }
    // The table was empty, too, or it has rows, and then there is a number for it.
    for table in empty {
        let table = schema
            .analyze_stats
            .table_stats_mut(NamespaceId::ROOT, &table);
        if table.row_count == Some(0) {
            table.row_count = Some(ROWS);
        }
    }
    for (table, rows) in counted {
        let table = schema
            .analyze_stats
            .table_stats_mut(NamespaceId::ROOT, &table);
        table.row_count = Some(rows);
    }
    let rules = schema.ident_rules();
    for (table, index, supposed) in new {
        let table = schema
            .analyze_stats
            .table_stats_mut(NamespaceId::ROOT, &table);
        table.row_count.get_or_insert(ROWS);
        let index = table.index_stats_mut(rules, &index);
        index.total_rows = Some(ROWS_OF_INDEX);
        index.avg_rows_per_distinct_prefix = supposed;
    }
}

/// The rows for a value in its first column, in its first two, and so on.
fn supposed(index: &Index) -> Vec<u64> {
    let mut rows: Vec<u64> = (0..index.columns.len())
        .map(|column| FIRST.get(column).copied().unwrap_or(FURTHER))
        .collect();
    if let Some(all) = rows.last_mut().filter(|_| index.unique) {
        *all = 1;
    }
    rows
}
