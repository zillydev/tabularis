use std::collections::{HashMap, HashSet};

use super::bit_values::typed_bit_number;
use super::helpers::{is_raw_sql_function, is_wkt_geometry};
use super::{fetch_all_rows, mysql_row_str, mysql_row_str_opt, TextProto};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DecimalPrecision {
    pub precision: u8,
    pub scale: u8,
}

impl DecimalPrecision {
    pub const MAX: Self = Self {
        precision: 65,
        scale: 30,
    };
}

#[derive(Default)]
pub(super) struct WhereColumnTypes {
    pub float_columns: HashSet<String>,
    pub decimal_columns: HashMap<String, DecimalPrecision>,
    pub text_columns: HashSet<String>,
    /// Read only when a key value is all digits.
    pub integer_columns: HashSet<String>,
    /// Lowercased, as MySQL column names ignore case. Read only when the
    /// caller asks for them (see `bit_values`).
    pub bit_columns: HashSet<String>,
    /// Lowercased, and read only when the caller asks for them.
    pub spatial_columns: HashSet<String>,
}

/// Which column types the values about to be written depend on.
#[derive(Clone, Copy, Default)]
pub(super) struct WrittenTypes {
    bit: bool,
    spatial: bool,
}

impl WrittenTypes {
    pub fn of<'a>(values: impl Iterator<Item = &'a serde_json::Value>) -> Self {
        values.fold(Self::default(), |needed, value| {
            let text = value.as_str().unwrap_or_default();
            Self {
                bit: needed.bit || typed_bit_number(value).is_some(),
                spatial: needed.spatial || is_raw_sql_function(text) || is_wkt_geometry(text),
            }
        })
    }
}

pub(super) fn parse_decimal_precision(
    precision: Option<&str>,
    scale: Option<&str>,
) -> DecimalPrecision {
    let Some(p) = precision
        .and_then(|s| s.trim().parse::<u8>().ok())
        .filter(|&p| (1..=65).contains(&p))
    else {
        return DecimalPrecision::MAX;
    };
    let s = scale
        .and_then(|s| s.trim().parse::<u8>().ok())
        .filter(|&s| s <= 30 && s <= p)
        .unwrap_or(0);
    DecimalPrecision {
        precision: p,
        scale: s,
    }
}

fn looks_like_decimal_literal(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty() && trimmed.parse::<f64>().is_ok()
}

const TEXT_DATA_TYPES: &[&str] = &[
    "char",
    "varchar",
    "tinytext",
    "text",
    "mediumtext",
    "longtext",
    "enum",
    "set",
];

const SPATIAL_DATA_TYPES: &[&str] = &[
    "geometry",
    "point",
    "linestring",
    "polygon",
    "multipoint",
    "multilinestring",
    "multipolygon",
    "geomcollection",
    "geometrycollection",
];

const INTEGER_DATA_TYPES: &[&str] = &["tinyint", "smallint", "mediumint", "int", "bigint"];

pub(super) fn looks_like_integer(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

pub(super) async fn get_where_column_types(
    pool: &sqlx::MySqlPool,
    text: TextProto,
    table: &str,
    pk_map: &HashMap<String, serde_json::Value>,
    expected_values: Option<&HashMap<String, serde_json::Value>>,
    written: WrittenTypes,
) -> Result<WhereColumnTypes, String> {
    let needs_float = pk_map
        .values()
        .chain(expected_values.into_iter().flat_map(|m| m.values()))
        .any(|v| v.as_f64().is_some_and(|f| f64::from(f as f32) != f));
    let needs_decimal = pk_map
        .values()
        .chain(expected_values.into_iter().flat_map(|m| m.values()))
        .any(|v| v.as_str().is_some_and(looks_like_decimal_literal) || v.as_f64().is_some());
    let needs_text = expected_values.is_some_and(|expected| {
        expected.iter().any(|(col, v)| {
            !pk_map.contains_key(col)
                && matches!(
                    v,
                    serde_json::Value::String(s)
                        if crate::drivers::common::decode_blob_wire_format(
                            s,
                            crate::drivers::common::DEFAULT_MAX_BLOB_SIZE,
                        )
                        .is_none()
                )
        })
    });
    let needs_integer = pk_map
        .values()
        .any(|v| v.as_str().is_some_and(looks_like_integer));
    if !needs_float
        && !needs_decimal
        && !needs_text
        && !needs_integer
        && !written.bit
        && !written.spatial
    {
        return Ok(WhereColumnTypes::default());
    }
    let mut data_types: Vec<String> = Vec::new();
    if needs_float {
        data_types.push("'float'".to_string());
    }
    if needs_decimal {
        data_types.push("'decimal'".to_string());
        data_types.push("'numeric'".to_string());
    }
    if needs_text {
        data_types.extend(TEXT_DATA_TYPES.iter().map(|ty| format!("'{ty}'")));
    }
    if written.bit {
        data_types.push("'bit'".to_string());
    }
    if needs_integer {
        data_types.extend(INTEGER_DATA_TYPES.iter().map(|ty| format!("'{ty}'")));
    }
    if written.spatial {
        data_types.extend(SPATIAL_DATA_TYPES.iter().map(|ty| format!("'{ty}'")));
    }
    let prec_expr = if needs_decimal {
        "CAST(numeric_precision AS CHAR), CAST(numeric_scale AS CHAR)"
    } else {
        "NULL, NULL"
    };
    let sql = format!(
        "SELECT column_name, LOWER(data_type), {prec_expr} FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = ? AND LOWER(data_type) IN ({})",
        data_types.join(", ")
    );
    let rows = fetch_all_rows(pool, text, &sql, &[table])
        .await
        .map_err(|error| format!("MySQL: Could not read column types for `{table}`: {error}"))?;
    let mut result = WhereColumnTypes::default();
    for row in &rows {
        let col_name = mysql_row_str(row, 0);
        let data_type = mysql_row_str(row, 1).to_ascii_lowercase();
        if data_type == "float" {
            result.float_columns.insert(col_name);
        } else if matches!(data_type.as_str(), "decimal" | "numeric") {
            let prec = mysql_row_str_opt(row, 2);
            let scale = mysql_row_str_opt(row, 3);
            result.decimal_columns.insert(
                col_name,
                parse_decimal_precision(prec.as_deref(), scale.as_deref()),
            );
        } else if TEXT_DATA_TYPES.contains(&data_type.as_str()) {
            result.text_columns.insert(col_name);
        } else if INTEGER_DATA_TYPES.contains(&data_type.as_str()) {
            result.integer_columns.insert(col_name);
        } else if data_type == "bit" {
            result.bit_columns.insert(col_name.to_lowercase());
        } else if SPATIAL_DATA_TYPES.contains(&data_type.as_str()) {
            result.spatial_columns.insert(col_name.to_lowercase());
        }
    }
    Ok(result)
}
