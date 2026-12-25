//! MySQL stores a quoted value in a BIT column as the bytes of its text
//! (`'7'` is `0x37`), so a number typed into a BIT cell is written as a number.

use std::collections::HashSet;

/// The number a cell's text holds when it is all decimal digits, as the grid
/// shows a BIT value.
pub(super) fn typed_bit_number(value: &serde_json::Value) -> Option<u64> {
    let text = value.as_str()?;
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `value` as a number when it is a number typed for one of `bit_columns`
/// (lowercased names, as a query may spell the column in any case).
pub(super) fn bit_number_for_column(
    bit_columns: &HashSet<String>,
    column: &str,
    value: serde_json::Value,
) -> serde_json::Value {
    match typed_bit_number(&value) {
        Some(number) if bit_columns.contains(&column.to_lowercase()) => number.into(),
        _ => value,
    }
}
