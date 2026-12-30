//! Writes that change exactly one row, for the data grid.

use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection};

use super::escape_identifier;
use crate::drivers::common::AMBIGUOUS_ROW;

/// Narrows `write`, which ends with the WHERE conditions of `push_where`, to
/// one row. Without a primary key they can fit several rows: exact copies are
/// interchangeable, so one of them is written, and rows that differ are refused.
pub(super) async fn limit_to_one_row(
    conn: &mut SqliteConnection,
    table: &str,
    write: &mut QueryBuilder<'_, Sqlite>,
    push_where: impl Fn(&mut QueryBuilder<'_, Sqlite>) -> Result<(), String>,
) -> Result<(), String> {
    if count_up_to_two(conn, "1", table, &push_where).await? <= 1 {
        return Ok(());
    }
    let columns = column_names(conn, table).await?;
    if count_up_to_two(conn, &exact_values(&columns), table, &push_where).await? > 1 {
        return Err(AMBIGUOUS_ROW.to_string());
    }
    // A column of that name hides the row id.
    let row_id = ["_rowid_", "rowid", "oid"]
        .into_iter()
        .find(|alias| !columns.iter().any(|name| name.eq_ignore_ascii_case(alias)))
        .ok_or_else(|| AMBIGUOUS_ROW.to_string())?;
    write.push(format!(
        " AND {row_id} = (SELECT {row_id} FROM \"{}\" WHERE ",
        escape_identifier(table)
    ));
    push_where(write)?;
    write.push(" LIMIT 1)");
    Ok(())
}

/// How many distinct `values` the matching rows have, counted up to two.
/// With the constant `1` it counts the rows themselves.
async fn count_up_to_two(
    conn: &mut SqliteConnection,
    values: &str,
    table: &str,
    push_where: &impl Fn(&mut QueryBuilder<'_, Sqlite>) -> Result<(), String>,
) -> Result<usize, String> {
    let distinct = if values == "1" { "" } else { "DISTINCT " };
    let mut query = QueryBuilder::new(format!(
        "SELECT {distinct}{values} FROM \"{}\" WHERE ",
        escape_identifier(table)
    ));
    push_where(&mut query)?;
    query.push(" LIMIT 2");
    let rows = query
        .build()
        .fetch_all(conn)
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows.len())
}

/// Every column in a form that tells apart what a comparison may not: text
/// under a case-insensitive collation, `1` and `1.0`, and, through `hex`,
/// text after a NUL character.
fn exact_values(columns: &[String]) -> String {
    columns
        .iter()
        .map(|name| {
            let name = escape_identifier(name);
            format!("quote(\"{name}\"), hex(\"{name}\")")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

async fn column_names(conn: &mut SqliteConnection, table: &str) -> Result<Vec<String>, String> {
    sqlx::query("SELECT name FROM pragma_table_xinfo(?1) WHERE hidden <> 1")
        .bind(table)
        .fetch_all(conn)
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(|row| row.try_get(0).map_err(|e| e.to_string()))
        .collect()
}

#[cfg(test)]
#[path = "single_row_tests.rs"]
mod tests;
