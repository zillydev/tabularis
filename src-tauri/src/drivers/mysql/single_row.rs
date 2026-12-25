//! Writes that change exactly one row, for the data grid.

use sqlx::{Executor as _, MySql, MySqlPool, QueryBuilder};

use super::{escape_identifier, exec_stmt, get_columns, TextProto};
use crate::drivers::common::AMBIGUOUS_ROW;
use crate::models::{ConnectionParams, TableColumn};

/// Run `write` (`UPDATE … SET …` or `DELETE FROM …`) on the row that
/// `push_where` describes. Without a primary key the description can fit
/// several rows: exact copies are interchangeable, so one of them is written,
/// and rows that differ are refused.
pub(super) async fn execute_on_one_row(
    params: &ConnectionParams,
    pool: &MySqlPool,
    text: TextProto,
    table: &str,
    mut write: QueryBuilder<'_, MySql>,
    push_where: impl Fn(&mut QueryBuilder<'_, MySql>) -> Result<(), String>,
) -> Result<u64, String> {
    if count_up_to_two(pool, text, "1", table, &push_where).await? > 1 {
        let columns = get_columns(params, table, None).await?;
        let copies = format!("DISTINCT {}", exact_values(&columns));
        if count_up_to_two(pool, text, &copies, table, &push_where).await? > 1 {
            return Err(AMBIGUOUS_ROW.to_string());
        }
    }
    write.push(" WHERE ");
    push_where(&mut write)?;
    write.push(" LIMIT 1");
    let result = if text.enabled {
        exec_stmt(pool, text, &write.into_sql()).await?
    } else {
        write
            .build()
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?
    };
    Ok(result.rows_affected())
}

/// How many rows selecting `values` from the matching rows gives, counted up
/// to two. The values stay on the server: a blob would not fit in a packet.
async fn count_up_to_two(
    pool: &MySqlPool,
    text: TextProto,
    values: &str,
    table: &str,
    push_where: &impl Fn(&mut QueryBuilder<'_, MySql>) -> Result<(), String>,
) -> Result<usize, String> {
    let mut query = QueryBuilder::new(format!(
        "SELECT 1 FROM (SELECT {values} FROM `{}` WHERE ",
        escape_identifier(table)
    ));
    push_where(&mut query)?;
    query.push(" LIMIT 2) AS matching");
    let rows = if text.enabled {
        pool.fetch_all(sqlx::raw_sql(&query.into_sql())).await
    } else {
        query.build().fetch_all(pool).await
    };
    rows.map(|rows| rows.len()).map_err(|e| e.to_string())
}

/// Every column in a form that `DISTINCT` compares exactly: text by its bytes,
/// not its collation, and `FLOAT` with all its digits.
fn exact_values(columns: &[TableColumn]) -> String {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let name = escape_identifier(&column.name);
            let value = match column.data_type.to_ascii_lowercase().as_str() {
                "float" => format!("`{name}` + 0e0"),
                "tinyint" | "smallint" | "mediumint" | "int" | "bigint" | "decimal" | "double"
                | "bit" | "year" | "date" | "time" | "datetime" | "timestamp" => {
                    format!("`{name}`")
                }
                _ => format!("HEX(`{name}`)"),
            };
            format!("{value} AS c{index}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, data_type: &str) -> TableColumn {
        serde_json::from_value(serde_json::json!({
            "name": name, "data_type": data_type, "is_pk": false, "is_nullable": true,
            "is_auto_increment": false, "is_generated": false,
        }))
        .unwrap()
    }

    #[test]
    fn values_a_comparison_would_blur_are_compared_exactly() {
        let columns = [
            column("n", "int"),
            column("f", "float"),
            column("t`x", "varchar"),
            column("e", "enum('a','A')"),
        ];
        assert_eq!(
            exact_values(&columns),
            "`n` AS c0, `f` + 0e0 AS c1, HEX(`t``x`) AS c2, HEX(`e`) AS c3"
        );
    }
}
